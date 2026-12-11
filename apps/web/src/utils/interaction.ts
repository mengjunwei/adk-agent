// 交互生命周期派生纯函数（ask_user 提问 / shell 审批统一单卡呈现）。
//
// 回放（replayToItems）与实时（applySseEvent）共用本模块的判定与构造：
// 一条交互调用（callId 键）在消息流里只落一张生命周期卡（InteractionItem），
// 吸收原本散落的三件套——业务 tool_call 卡 + 灰色"审批已处理"回放条 + held 卡。
// 阶段语义（原 ask-pill 药丸与内嵌审批条统一进单卡的四态）：
// - pending：等待表（GET approvals）或实时 approval_requested 命中该 callId——
//   交互形态（ask=输入框 / shell=按钮组，即原 ApprovalCard 能力），由渲染层标注；
// - held：transcript 有挂起证据（confirmation_pending result）但不在等待表——
//   中性"等待用户回答"（孤儿挂起：服务重启丢等待表的僵尸态）；
// - settled：终局 result 已落库——decision 承载已回答/已允许/已拒绝；
// - unknown：仅有审批行证据（tool 行缺失）——灰色"审批已处理"（原灰条语义）。
import type { UiItem } from '@/state/chat';
// ask 双键解析单点在 askCard.parseAskQuestions（评审收敛：与 InteractionCard
// 结构化渲染共用同一实现——两处独立实现曾存在键优先级漂移风险）
import { ASK_DECLINED_ANSWER, parseAskQuestions } from '@/utils/askCard';
import {
  deriveResultSummary,
  isConfirmationPendingResponse,
  isErrorResponse,
} from '@/utils/replayRows';
import { parseToolArgs, shellCommand } from '@/utils/toolDisplay';

/** ask_user 待审批项的 tool 名判定键（与 builtin-tools ask_user 工具名同源）。 */
export const ASK_USER_TOOL = 'ask_user';

/** 后端纯批准占位回答（ask_user.rs Approve{answer:None} 注入的机器文本——非用户
 * 原话，展示侧视同"无文本回答"）。 */
export const CONFIRMED_PLACEHOLDER = 'The user has confirmed';

/** 拒绝决定证据标记（模型可见拒绝文案英文化后的稳定子串——server-core shell
 * "denied by operator" / builtin-tools ask_user "declined to answer"；错误码
 * 前缀形态 tool.shell.denied / tool.ask_user.denied 一并覆盖；另含前端拒绝
 * 固定文案——它走后端 approve 通道原样回执落库，无 deny 语义标记。消费口径
 * 分键：标记在 error 键（后端 deny 通道受控文案）按子串命中；固定文案在
 * answer 键（用户自由文本同键）仅全文相等命中——decisionOfResponse 内，
 * 截断 JSON 兜底（deniedByText）仍走子串（机器序列化串非自由文本）。 */
const DENY_MARKERS = [
  'denied by operator',
  'declined to answer',
  'tool.shell.denied',
  'tool.ask_user.denied',
  ASK_DECLINED_ANSWER,
];

/** 交互卡类型：ask=提问回答（输入框形态）；exec=命令/操作审批（按钮组形态）。 */
export type InteractionType = 'ask' | 'exec';

/** 终局决定：已回答（ask）/ 已允许 / 已拒绝。 */
export type InteractionDecision = 'answered' | 'allowed' | 'denied';

/**
 * approval_resolved 终态行/事件的 outcome → 交互卡落定参数（实时与回放同源）。
 * outcome 词表（wire ApprovalResolved）："approved" / "denied" / "answered"；
 * "timeout" 为旧 TTL 语义（存量行回放兼容——超时自动拒绝）。unknown 值前向
 * 兼容按 denied 收口（保守：不再亮按钮）。
 */
export function settledOfOutcome(
  outcome: string,
  tool: string,
  text: string,
): {
  decision: InteractionDecision;
  answer: string;
  resultSummary: string;
  resultIsError: boolean;
} {
  switch (outcome) {
    case 'approved':
      return {
        decision: 'allowed',
        answer: '',
        resultSummary: text || '已允许执行',
        resultIsError: false,
      };
    case 'answered':
      return {
        decision: 'answered',
        answer: text,
        resultSummary: text || '已回答',
        resultIsError: false,
      };
    case 'denied':
      return {
        decision: 'denied',
        answer: '',
        resultSummary: text || '已拒绝',
        resultIsError: true,
      };
    default:
      // timeout（存量行）/ 未知值：超时自动拒绝语义文案
      return {
        decision: 'denied',
        answer: '',
        resultSummary:
          text || (tool === ASK_USER_TOOL ? '等待回答超时，已自动继续' : '审批超时，已自动拒绝'),
        resultIsError: true,
      };
  }
}

/** 「总是允许」前缀建议（后端联动批 1：ApprovalRequested.suggestions 元素同形——
 * wire ApprovalSuggestion camelCase）。tokens 为词级前缀候选，runsScripts 警示
 * 前缀会执行项目脚本。 */
export interface RememberSuggestion {
  tokens: string[];
  runsScripts: boolean;
}

/**
 * 前缀建议现算（恢复链兜底）：实时卡用 SSE 事件下发的后端建议（单一权威）；
 * 刷新恢复链的恢复卡只有等待表 preview（命令文本）——按与后端
 * tools::suggestion 同语义现算候选（词级前 2 词/前 1 词两档 + runsScripts 表）。
 * offered-only 的安全边界在后端 approve 复核（validate_remember_prefix），
 * 前端候选只是呈现面——伪造候选落库会被服务端拦死。
 */
export function suggestRememberPrefixes(command: string): RememberSuggestion[] {
  const words = (command ?? '').trim().split(/\s+/).filter(Boolean);
  const plain = words.length > 0
    && words.every((w, i) =>
      /^[A-Za-z0-9+\-_.:=,+@%/]+$/.test(w) && !(i === 0 && w.includes('=')),
    );
  if (!plain) return [];
  const DENYLIST = ['sh', 'bash', 'env', 'xargs', 'eval', 'exec', 'sudo', 'nohup', 'pwsh', 'powershell', 'cmd'];
  if (DENYLIST.includes(words[0] ?? '')) return [];
  const second = words[1] ?? '';
  const runsScripts = ['make', 'just', 'gradle', './gradlew', 'mvn', 'rake', 'tox', 'nox'].includes(words[0] ?? '')
    || (words[0] === 'cargo' && !['fmt', 'metadata', 'tree', '--version', 'search'].includes(second))
    || (['npm', 'pnpm', 'yarn', 'bun'].includes(words[0] ?? '') && ['test', 'run', 'start', 'install', 'ci', 'exec', 'build'].includes(second))
    || ['npx', 'bunx', 'node', 'deno', 'python', 'python3', 'ruby', 'perl', 'go'].includes(words[0] ?? '')
    || (words[0] ?? '').includes('/');
  const out: RememberSuggestion[] = [];
  if (words.length >= 2) out.push({ tokens: words.slice(0, 2), runsScripts });
  out.push({ tokens: words.slice(0, 1), runsScripts });
  return out;
}

/**
 * 交互生命周期卡（单一 UiItem 承载一次 ask_user/审批调用的全生命周期）：
 * tool_call 业务卡、tool_result 回填、approval_requested 审批行三处证据按
 * callId 聚合到本项，phase 由证据与等待表标注共同决定（见模块头注释）。
 */
export interface InteractionItem {
  kind: 'interaction';
  id: string;
  /** 审批寻址统一键（SSE functionCallId / 等待表 callId / 落库行同键） */
  callId: string;
  tool: string;
  type: InteractionType;
  phase: 'pending' | 'held' | 'settled' | 'unknown';
  /** 问题文本（ask）——tool_call/approval 行 args 双键提取（questions JSON 串数组
   * 取首项 / question 直挂）；空串=未取得（展示回落参数/占位文案） */
  question: string;
  /** 命令文本（exec）——args.command/cmd；空串=未取得（展示回落工具名） */
  command: string;
  /** 终局决定（phase=settled 时非 null；unknown/held 为 null） */
  decision: InteractionDecision | null;
  /** ask 用户回答文本（结构性取得时）；空串=无文本（展示"已回答"） */
  answer: string;
  /** settled 后真实结果摘要（exec 已允许的输出 / 拒绝原因 / 失败详情） */
  resultSummary: string;
  /** settled 终态是否失败（exec 已允许后执行失败——详情红显） */
  resultIsError: boolean;
  /** 原始参数/preview JSON 文本（展示兜底与 title） */
  args?: string;
  /** 「总是允许」前缀建议（后端联动批 1）：实时卡 = SSE 事件下发（后端单一
   * 权威）；恢复卡 = 从命令文本现算（suggestRememberPrefixes 兜底）。空数组/
   * 缺席 = 无建议（词法失格/denylist/非 shell——记住入口不渲染）。 */
  suggestions?: RememberSuggestion[];
}

/** 工具名 → 交互类型（ask_user 提问；其余 governed 工具按命令/操作审批呈现）。 */
export function interactionTypeOf(tool: string): InteractionType {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  return base === ASK_USER_TOOL ? 'ask' : 'exec';
}

/** 从参数/preview JSON 文本提取语义 prompt（ask 取问题 / exec 取命令）。 */
export function extractPrompt(
  tool: string,
  argsText: string | undefined,
): { question: string; command: string } {
  const type = interactionTypeOf(tool);
  if (type === 'ask') {
    // askCard 单点解析取首问（多问队列 questions JSON 串 / 单问直挂——
    // 语义优先级与 InteractionCard 结构化渲染一致，不再两处各判）
    return {
      question: parseAskQuestions(parseToolArgs(argsText))[0]?.question ?? '',
      command: '',
    };
  }
  return { question: '', command: shellCommand(argsText) };
}

/**
 * 终局响应 → 决定派生（回放与实时同源的判定核心）：
 * - confirmation_pending → 挂起（未终局）；
 * - 拒绝标记命中 → denied（error 键子串 / answer 键固定文案全文相等——分键口径
 *   见 DENY_MARKERS 注；原因留在 resultSummary 红显，两源灰显一致）；
 * - ask_user 回答键 → answered（占位机器文本视同无文本——展示"已回答"）；
 * - 其余 → exec 允许（执行输出/失败详情可见）或 ask 已回答（无文本）。
 */
export function decisionOfResponse(
  tool: string,
  response: unknown,
): {
  pending: boolean;
  decision: InteractionDecision | null;
  answer: string;
  resultSummary: string;
  resultIsError: boolean;
} {
  if (isConfirmationPendingResponse(response)) {
    return { pending: true, decision: null, answer: '', resultSummary: '', resultIsError: false };
  }
  const o =
    response && typeof response === 'object' && !Array.isArray(response)
      ? (response as Record<string, unknown>)
      : null;
  const rawAnswer = typeof o?.['answer'] === 'string' ? o['answer'].trim() : '';
  const answer = rawAnswer && rawAnswer !== CONFIRMED_PLACEHOLDER ? rawAnswer : '';
  const errText = typeof o?.['error'] === 'string' ? o['error'] : '';
  // 拒绝判定分键口径：
  // - error 键（后端 deny 通道）：后端受控文案，子串命中（错误码前缀/英文标记
  //   内嵌于更长错误文本——子串口径保留）；
  // - answer 键（前端拒绝固定文案走 approve 通道原样回执落库）：仅全文相等命中
  //   ——子串口径会误判含该文案子串的用户自由文本（评审 M-1：引用该文案提问的
  //   回答被误判 declined）；answer 键无后端 deny 标记（deny 文案走 error 键），
  //   精确匹配不漏真实拒绝，刷新回放与实时落定同源
  const denied =
    DENY_MARKERS.some((m) => errText.includes(m)) || rawAnswer === ASK_DECLINED_ANSWER;
  const decision: InteractionDecision = denied
    ? 'denied'
    : interactionTypeOf(tool) === 'ask'
      ? 'answered'
      : 'allowed';
  return {
    pending: false,
    decision,
    answer: decision === 'answered' ? answer : '',
    resultSummary: deriveResultSummary(response),
    resultIsError: isErrorResponse(response),
  };
}

/**
 * SSE finished summary 是否确认挂起响应（实时侧 held 判定——translate.rs summarize
 * 是 200 字符 JSON 串）：可解析则走结构判定（与回放同口径）；截断解析失败时按
 * serde 紧凑序列化子串兜底（`"status":"confirmation_pending"` 无空格形态）。
 */
export function isConfirmationPendingSummary(summary: string): boolean {
  if ((summary ?? '').includes('"status":"confirmation_pending"')) return true;
  try {
    return isConfirmationPendingResponse(JSON.parse(summary));
  } catch {
    return false;
  }
}

/** SSE summary 尽力解析为响应对象（截断 JSON 解析失败返回 null——调用方走文本标记兜底）。 */
export function parseSummaryResponse(summary: string): Record<string, unknown> | null {
  try {
    const v: unknown = JSON.parse(summary);
    return v && typeof v === 'object' && !Array.isArray(v)
      ? (v as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** 截断 JSON 兜底用的拒绝文本标记判定（ DENY_MARKERS 子串命中）。 */
export function deniedByText(text: string): boolean {
  return DENY_MARKERS.some((m) => (text ?? '').includes(m));
}

/**
 * 等待表/实时挂起标注 + 恢复链合成（渲染前派生，回放与实时共用）：
 * 1. held/unknown 生命周期卡命中等待 callId → 升级 pending 交互态（回放态恢复卡）；
 * 2. 等待表条目在消息流无生命周期证据时（回放缺行/装载残缺）追加合成 pending 卡
 *    ——恢复交互能力不丢（原底部恢复卡语义内联化，追加在流尾=最新挂起位）。
 */
export function withInteractionPending(
  items: UiItem[],
  pendingCallIds: ReadonlySet<string>,
  restoredRows: ReadonlyArray<{ callId: string; tool: string; preview: string }>,
): UiItem[] {
  const seen = new Set<string>();
  const out = items.map((it) => {
    if (it.kind === 'interaction') {
      seen.add(it.callId);
      if ((it.phase === 'held' || it.phase === 'unknown') && pendingCallIds.has(it.callId)) {
        return { ...it, phase: 'pending' as const };
      }
    }
    return it;
  });
  for (const row of restoredRows) {
    if (!row.callId || seen.has(row.callId)) continue;
    seen.add(row.callId);
    const prompt = extractPrompt(row.tool, row.preview);
    out.push({
      kind: 'interaction',
      id: `restore-${row.callId}`,
      callId: row.callId,
      tool: row.tool,
      type: interactionTypeOf(row.tool),
      phase: 'pending',
      question: prompt.question,
      command: prompt.command,
      decision: null,
      answer: '',
      resultSummary: '',
      resultIsError: false,
      args: row.preview,
      // 恢复卡建议兜底：等待表无 suggestions 通道——从命令现算（后端复核兜安全）
      suggestions:
        prompt.command && interactionTypeOf(row.tool) === 'exec'
          ? suggestRememberPrefixes(prompt.command)
          : [],
    });
  }
  return out;
}
