// 留言板摘要信封识别（智能体间信封过滤，与 subagentNotice 同层同收口）：
// resume 轮 board 消费端把 digest 引导行作为额外 Text part 追加进本轮 user turn
//（agent/service.rs board_digest 注入点），落库按 parts 原序**无分隔拼接**
//（translate.rs 审查 I1 口径）——两种形态：
// ① 纯摘要行：resume 空轮（用户未发消息）digest 独立成 user 行（真机 01a2535a
//    ordinal 32）；
// ② 尾部拼接：用户文本 + digest 无分隔同行（用户消息与系统注入同一气泡的直接
//    来源，终验 D-2）。
// 该行是系统给模型的引导信息而非用户发言，照常渲染会以用户口吻气泡展示（且
// 与用户真实消息混排）。识别恒在 MessageBubble 渲染层收口——回放与实时两源
// 同源（与 parseSubagentNotice 同一策略）。
//
// 展示裁决：**只剥不显**。注入点是每轮 run 开始前（agent/service.rs——用户板
// 已建即注入，不限 resume 轮），落库行 = 用户原文 + digest；实时气泡是用户输入
// 原文（无此行）。此前把它渲染成气泡上方的系统旁注，结果是刷新回放多出一块
// 实时没有的内容，且「Use get_channels/list_threads to browse.」是给模型的工具
// 引导，对用户零信息（参照实现无此元素）。纯摘要行（本轮无用户发言）整行不出。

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

/**
 * 定位并剥离 user 行中的 board digest 段（尾部拼接形态——digest 恒为 parts 尾部
 * 追加，永不前置于用户文本）。文本部分（信封正文等）含 "Message board: " 字样
 * 的误伤防线：仅当命中点之后无用户内容锚（digest 是行尾缀）或整行即摘要时剥离
 * ——从命中点到串尾全部是摘要段（摘要本身单行无换行；换行后内容视为用户正文
 * 不剥离）。
 */
export function splitBoardDigest(text: unknown): BoardDigestSplit {
  if (typeof text !== 'string') return { userText: '', digest: null };
  for (const prefix of DIGEST_PREFIXES) {
    const idx = text.indexOf(prefix);
    if (idx === -1) continue;
    // 命中段须延伸到串尾（摘要恒为 parts 尾部；行中任意位置出现后到尾全是摘要）
    const segment = text.slice(idx);
    // 多行拼接防线：命中点若与串尾之间出现换行，换行后的内容不属摘要（用户
    // 后续输入或信封正文）——仅剥离命中点到首个换行前且其确以摘要句式结尾
    const lineEnd = segment.indexOf('\n');
    const candidate = lineEnd === -1 ? segment : segment.slice(0, lineEnd);
    if (!isDigestLine(candidate)) continue;
    return {
      // 剥离点两侧的换行归一（前段尾换行+摘要段头换行拼成双换行——取单换行）
      userText: (
        text.slice(0, idx).replace(/\n+$/, '') + (lineEnd === -1 ? '' : segment.slice(lineEnd))
      ).trim(),
      digest: candidate,
    };
  }
  return { userText: '', digest: null };
}

/**
 * 纯摘要行判定：整行只有 digest、剥离后无用户发言（resume 空轮——本轮 user turn
 * 仅系统注入）。派生层据此整行滤除（不出气泡也不留空白行）。
 */
export function isBoardDigestOnly(text: unknown): boolean {
  const { digest, userText } = splitBoardDigest(text);
  return digest !== null && userText.trim().length === 0;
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
