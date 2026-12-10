// 留言板注入内容识别（智能体间信封过滤，与 subagentNotice 同层同收口）：
// 每轮 run 开始前 board 消费端把系统注入文本作为额外 Text part 追加进本轮 user
// turn（agent/service.rs 注入点，parts 原序落库、按 `\n` 拼接进 text 列）：
// ① digest 引导行（board_digest）：用户文本 + digest 同行（真机 01a25df9）或
//    独立成行（resume 空轮，真机 01a2535a ordinal 32）；
// ② 来信信封（drain_pending，≤8 条/轮）：digest 之后逐条追加——订阅的频道有
//    新帖时投递给本会话（board/store.rs 投递臂 → board/envelope.rs 渲染）。
// 两者都是系统给模型的信息而非用户发言。识别恒在 MessageBubble 渲染层收口——
// 回放与实时两源同源（与 parseSubagentNotice 同一策略）；实时气泡是用户输入
// 原文（无注入内容），注入内容只出现在落库回放行。
//
// 展示裁决：
// - digest：**只剥不显**。「Use get_channels/list_threads to browse.」是给模型的
//   工具引导，对用户零信息（参照实现无此元素）；纯摘要行（本轮无用户发言）
//   整行不出。
// - 来信信封：**剥出气泡，渲染成来信行**（用户裁定「留言板来信不该渲染在用户
//   气泡里」）。信封是别的会话发来的消息，此前混在用户气泡正文里，读起来像
//   用户自己说的。形态参照 ZCode：`chat.message.mailbox.from`「来自 {sessionId}
//   的新消息」+ 来源徽标行（PNn：输入内容下方的一行弱色说明）。

/** digest 固定文案两条（board/store.rs board_digest 全量——引导信息非自由文本） */
const DIGEST_PREFIXES = [
  'Message board: ', // 有频道形态：`Message board: {n} channels, {m} unread notices. Use ...`
  'The message board is ready', // 零频道形态：`(no channels yet). Use the post tool ...`
] as const;

/** 摘要解析结果：剥离摘要后的用户原文 + 摘要全文（无摘要时 digest 为 null）。 */
export interface BoardDigestSplit {
  /** 用户真实消息原文（摘要剥离后；纯摘要行为空串） */
  userText: string;
  /** 摘要全文（识别失败为 null——照常渲染用户气泡） */
  digest: string | null;
}

/** 留言板来信信封（crates/board/src/envelope.rs 两种渲染形态，行首锚定）。 */
export interface BoardEnvelope {
  /** board=频道帖（`posted a new message`）/ thread=线程回复（`replied`） */
  kind: 'board' | 'thread';
  /** 投递目标：频道名 / 线程根帖 id */
  target: string;
  /** 发帖会话 id（信封首行原文） */
  author: string;
  /** 正文预览（≤1KB，可多行；超长带 `[...truncated. Use read_post for the rest.]` 标记） */
  preview: string;
  /** 信封全文（首行 + 预览）——来信行 title 文案 */
  raw: string;
}

/** 注入内容解析结果：用户原文 + 摘要 + 来信信封（按落库顺序）。 */
export interface BoardInjectedSplit {
  /** 用户真实消息原文（摘要与信封均剥离后；本轮无用户发言为空串） */
  userText: string;
  digest: string | null;
  envelopes: BoardEnvelope[];
}

// 信封首行（行首锚定；`(.+?)` 非贪婪——频道名含 `]` 时以「] {作者} posted」收口）
/** 频道帖：`[board/{channel}] {author} posted a new message: {preview}` */
const BOARD_POST_HEAD = /^\[board\/(.+?)\] (\S+) posted a new message: ?(.*)$/;
/** 线程回复：`[thread {root}] {author} replied: {preview}` */
const THREAD_REPLY_HEAD = /^\[thread (\S+)\] (\S+) replied: ?(.*)$/;
/** 信封存在的廉价预判（免对每行跑首行正则——派生层每帧对全部用户行求值） */
const MAYBE_ENVELOPE = /\] \S+ (?:posted a new message|replied): /;

/** 信封收集中的中间态（首行命中后的续行归集）。 */
interface EnvelopeDraft {
  head: Omit<BoardEnvelope, 'preview' | 'raw'>;
  /** 首行冒号后的正文起始（预览首行） */
  first: string;
  /** 信封各行（首行 + 预览续行）——raw 的数据源 */
  lines: string[];
}

function parseEnvelopeHead(line: string): EnvelopeDraft | null {
  const post = BOARD_POST_HEAD.exec(line);
  if (post?.[1] !== undefined)
    return {
      head: { kind: 'board', target: post[1], author: post[2] ?? '' },
      first: post[3] ?? '',
      lines: [line],
    };
  const reply = THREAD_REPLY_HEAD.exec(line);
  if (reply?.[1] !== undefined)
    return {
      head: { kind: 'thread', target: reply[1], author: reply[2] ?? '' },
      first: reply[3] ?? '',
      lines: [line],
    };
  return null;
}

/**
 * 定位并摘除 digest 段（digest 恒为用户文本之后的尾部追加，永不前置）。文本含
 * "Message board: " 字样的误伤防线：仅当命中行以摘要句式开头才摘除——命中点到
 * 首个换行前是摘要，换行后的内容不属摘要（保留）。rest = 摘要之外的全文（不
 * trim——调用方按各自口径收口）。
 */
function stripDigest(text: string): { rest: string; digest: string | null } {
  for (const prefix of DIGEST_PREFIXES) {
    const idx = text.indexOf(prefix);
    if (idx === -1) continue;
    const segment = text.slice(idx);
    // 多行拼接防线：命中点若与串尾之间出现换行，换行后的内容不属摘要（用户
    // 后续输入或信封正文）——仅剥离命中点到首个换行前且其确以摘要句式结尾
    const lineEnd = segment.indexOf('\n');
    const candidate = lineEnd === -1 ? segment : segment.slice(0, lineEnd);
    if (!isDigestLine(candidate)) continue;
    return {
      // 剥离点两侧的换行归一（前段尾换行+摘要段头换行拼成双换行——取单换行）
      rest: text.slice(0, idx).replace(/\n+$/, '') + (lineEnd === -1 ? '' : segment.slice(lineEnd)),
      digest: candidate,
    };
  }
  return { rest: text, digest: null };
}

/**
 * 剥离 user 行中的 board digest 段（信封同剥——见 splitBoardInjected）。无摘要时
 * 返回 `{ userText: '', digest: null }`（调用方回落原文渲染）。
 */
export function splitBoardDigest(text: unknown): BoardDigestSplit {
  if (typeof text !== 'string') return { userText: '', digest: null };
  const { userText, digest } = splitBoardInjected(text);
  if (digest === null) return { userText: '', digest: null };
  return { userText, digest };
}

/**
 * 剥离 user 行的全部 board 注入内容：digest（只剥不显）+ 来信信封（逐条解析）。
 * 信封以行首锚定——一封信封 = 首行 + 其后的预览续行，直到下一封信封首行或串尾；
 * 首行之前的行（用户原文）全部保留。userText 恒为用户可见文本（无注入时即原文
 * trim）。
 */
export function splitBoardInjected(text: unknown): BoardInjectedSplit {
  if (typeof text !== 'string') return { userText: '', digest: null, envelopes: [] };
  // CRLF 归一（信封首行按行首锚定；落库形态为 LF，防 Windows 端写入的回车残留）
  const { rest, digest } = stripDigest(text.replace(/\r\n/g, '\n'));
  if (!MAYBE_ENVELOPE.test(rest)) return { userText: rest.trim(), digest, envelopes: [] };
  const kept: string[] = [];
  const drafts: EnvelopeDraft[] = [];
  let current: EnvelopeDraft | null = null;
  for (const line of rest.split('\n')) {
    const head = parseEnvelopeHead(line);
    if (head) {
      drafts.push(head);
      current = head;
      continue;
    }
    if (current) current.lines.push(line);
    else kept.push(line);
  }
  const envelopes: BoardEnvelope[] = drafts.map((draft) => ({
    ...draft.head,
    // 预览 = 首行冒号后的正文 + 其后的续行（预览自身可多行）
    preview: [draft.first, ...draft.lines.slice(1)].join('\n'),
    raw: draft.lines.join('\n'),
  }));
  return { userText: kept.join('\n').trim(), digest, envelopes };
}

/**
 * 纯摘要行判定：整行只有 digest、无用户发言也无来信（resume 空轮——本轮 user
 * turn 仅系统引导）。派生层据此整行滤除（不出气泡也不留空白行）。带来信的行
 * 为假——来信行要渲染。
 */
export function isBoardDigestOnly(text: unknown): boolean {
  const { digest, envelopes, userText } = splitBoardInjected(text);
  return digest !== null && envelopes.length === 0 && userText.trim().length === 0;
}

/** 摘要句式判定（两条固定文案的尾锚——防普通文本误伤）：单行且含关键句式。 */
function isDigestLine(line: string): boolean {
  if (line.includes('\n')) return false;
  return (
    // 有频道：固定开头 + 固定尾句
    line.startsWith('Message board: ') ||
    // 零频道：固定开头 + 固定尾句
    line.startsWith('The message board is ready')
  );
}
