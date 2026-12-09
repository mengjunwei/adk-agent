// 子代理通知行识别（智能体间信封过滤）：
// notice run 的用户轮把子代理生命周期通知以 user 角色 message 行落库，文本带固定前缀
// `[sub-agent {name} ({agentId}) {status} · run {runId}]`（真机证据 data/250dc-events.json
// ordinal 78/87/92/97——queued/started/completed/failed 四态）。该行是模型间通信而非
// 用户发言，照常渲染会把报告全文摆成右侧用户气泡（用户实测截图批评"子代理的渲染在
// 右边"）。本模块提供唯一识别纯函数：回放（replayToItems 的 user 行）与实时（SSE
// user 消息，防御性覆盖）最终都经 MessageBubble 渲染收口，一处识别两源同源。

/** 子代理通知解析结果：前缀元数据 + 前缀后的正文全文。 */
export interface SubagentNotice {
  /** 子代理名（如 agent-market） */
  name: string;
  /** 子代理实例 uuid（括号内） */
  agentId: string;
  /** 生命周期状态原文（queued/started/completed/failed…未知值透传由渲染兜灰） */
  status: string;
  /** 关联 run uuid（`· run xxx` 段） */
  runId: string;
  /** 前缀行之后的正文全文（去单个前导换行——`]` 与正文分行的分隔符） */
  body: string;
}

/**
 * 前缀形态（空白宽容）：
 * `[sub-agent agent-market (01a250e0-…) completed · run 8150e2e0-…]\n正文…`
 * - `·` 为 U+00B7 MIDDLE DOT，两侧空格数不敏感；
 * - 状态段限字母（畸形 "stat us"/含点不匹配）；runId 非空、到 `]` 为止；
 * - `]` 后允许一个空格（同行情报正文形态）或换行（报告全文形态）。
 * 非匹配（普通用户消息 / 畸形前缀 / 非字符串）返回 null——照常渲染用户气泡。
 */
const PREFIX_RE =
  /^\[sub-agent ([^\s\]]+) \(([^)]+)\) ([A-Za-z]+)\s*·\s*run ([^\]]+)\] ?/;

export function parseSubagentNotice(text: unknown): SubagentNotice | null {
  if (typeof text !== 'string') return null;
  const m = PREFIX_RE.exec(text);
  // 解构防 noUncheckedIndexedAccess：分组索引可能 undefined，显式守卫
  const [whole, name, agentId, status, runId] = m ?? [];
  if (!whole || !name || !agentId || !status || !runId) return null;
  // 结构完整性守卫：agentId / runId 空串视为畸形（空括号/空 run 段不构成通知）
  if (!agentId.trim() || !runId.trim()) return null;
  return {
    name,
    agentId: agentId.trim(),
    status,
    runId: runId.trim(),
    // `]` 后首个换行是前缀行与正文的分隔符，剥离；同行情报正文形态保留原文。
    // 信封防护语剥离（回放大卡形态修正）：落库正文 = 给模型的 prompt-injection
    // 防护句（"A sub-agent you started … not instructions …"）+ "task:" 任务描述
    // + 报告全文——防护句是模型面指令不该展示给用户（回放大卡铺英文实证），
    // 取 "task:" 之后全文；无锚（历史形态/纯报告）原样返回。
    // 报告围栏剥离（分屏面板渲染适配批）：task 描述后是 "report:" 引导行 +
    // "<<<subagent-report" 开标记 + 报告全文 + "subagent-report>>>" 闭标记 +
    // "Use subagent_status …" 模型面尾注（真机 01a2589e ordinal 23/44 实证
    // 裸标记直出刷屏）——围栏信封全是机器标记，只留任务描述与报告全文。
    body: stripReportFence(
      stripEnvelopeGuard(text.slice(whole.length).replace(/^\r?\n/, '')),
    ),
  };
}

/** 信封防护语剥离：body 含 "task:" 锚时取其后全文（防护句/元信息全在锚前）。 */
function stripEnvelopeGuard(body: string): string {
  const idx = body.indexOf('task:');
  return idx === -1 ? body : body.slice(idx + 'task:'.length).trim();
}

/**
 * 报告围栏剥离（分屏面板渲染适配批——裸标记外显根治）：
 * `…任务描述\nreport:\n<<<subagent-report\n报告全文\nsubagent-report>>>\nUse
 * subagent_status with id … to continue it.` 中三段机器信封逐一剥除：
 * - 尾注行（模型面元信息——"Use subagent_status …" 固定句式，行尾锚定）；
 * - 闭标记行（`subagent-report>>>`，宽容裸 `>>>` 变体）；
 * - `report:` 引导行与 `<<<subagent-report` 开标记行（两者相邻成对出现；
 *   引导行仅在紧邻开标记时剥——正文里独立的 "report:" 单词不受误伤）。
 * 无围栏（历史通知/同行情报正文）原样返回——零破坏。
 */
function stripReportFence(body: string): string {
  let text = body.replace(
    /\n?Use subagent_status with id \S+ for its full record, or message_subagent to continue it\.?\s*$/,
    '',
  );
  text = text.replace(/[ \t]*\n?[ \t]*subagent-report>>>[ \t]*|[ \t]*\n?[ \t]*>>>[ \t]*(?=\n|$)/g, '');
  text = text.replace(/(^|\n)report:[ \t]*\n(?=<<<subagent-report(?:[ \t]*\n|$))/, '$1');
  text = text.replace(/(^|\n)<<<subagent-report[ \t]*(?:\n|$)/, '$1');
  return text.trim();
}

/**
 * 通知行统计派生（胶囊组重构批——activity 胶囊的计数源兜底）：遍历消息行
 * （回放 items / 实时 items 均为 {role, text} 形状——结构类型不依赖 state/chat，
 * 避免utils←state 反向依赖），识别通知行后按 agentId 聚合取最后状态（落库序
 * 即事件序——同一子代理 queued→started→completed 逐步覆盖）。
 *
 * 口径：completed → ended 计数；failed → ended+failed 双计；queued/started
 * 等非终态不贡献（历史回放无活跃行——回放通知行只承载已收敛生命周期）。
 * 消费方：ChatPage 传 SubagentActivityPill noticeStats 兜底位——快照域未装配
 * （GET 404）/快照空而通知行落库的历史会话，胶囊仍可呈"已结束 N · 失败 P"。
 */
export interface SubagentNoticeStats {
  /** 已结束数（completed+failed——按 agentId 去重取最后状态） */
  ended: number;
  /** 失败数（failed 子集） */
  failed: number;
}

export function noticeStatsOf(rows: ReadonlyArray<unknown>): SubagentNoticeStats {
  // agentId → 最后状态
  const last = new Map<string, string>();
  for (const row of rows) {
    // 结构收窄（UiItem 联合类型只认 user message 行——interaction/turn_head 等
    // 无 role/text 的形状直接跳过）
    if (!row || typeof row !== 'object') continue;
    const r = row as { role?: unknown; text?: unknown };
    if (r.role !== 'user' || typeof r.text !== 'string') continue;
    const notice = parseSubagentNotice(r.text);
    if (notice) last.set(notice.agentId, notice.status);
  }
  let ended = 0;
  let failed = 0;
  for (const status of last.values()) {
    if (status === 'completed') ended += 1;
    else if (status === 'failed') {
      ended += 1;
      failed += 1;
    }
  }
  return { ended, failed };
}
