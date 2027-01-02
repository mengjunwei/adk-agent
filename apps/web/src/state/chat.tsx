// 聊天 UI 状态机：SseEvent 分发（applySseEvent 纯函数）+ Context 装配。
// 渲染链第一段（rAF 合帧）在 hooks.ts，本文件只做确定性归约。
import { createContext, useContext, useReducer, type Dispatch, type ReactNode } from 'react';
import type {
  ErrorEnvelope,
  EventDto,
  GoalSnapshot,
  SubagentSnapshot,
  SseEvent,
} from '@/api/types';
import type { UsageBreakdownItem } from '@/components/UsageBar';
import {
  businessCallIdOf,
  codecPartsOf,
  codecResultsOf,
  deriveResultSummary,
  deriveToolLabel,
  isCodecRowMeta,
  isErrorResponse,
  isOutcomeUnknownResponse,
  isPlaceholderConfirmation,
  modelSwitchOf,
  stripAttachmentNoteLines,
  userAttachmentRefsOf,
} from '@/utils/replayRows';
import { estimateReasoningMs } from '@/utils/reasoning';
import {
  decisionOfResponse,
  deniedByText,
  extractPrompt,
  interactionTypeOf,
  isConfirmationPendingSummary,
  parseSummaryResponse,
  settledOfOutcome,
  suggestRememberPrefixes,
  type InteractionDecision,
  type InteractionItem,
} from '@/utils/interaction';

/**
 * 用户消息附件元数据（当轮实时链路 + 回放轻引用）：run 请求携带 UploadAck.id，
 * 气泡附件区按 kind/mime 分流缩略图或文件胶囊。
 * 期B B2 回放修复（正法）：归一化注锚后 codec 行 meta.parts 携带
 * annotations.fileId 轻引用（executor.rs user_content_of 同源）——回放路径据
 * fileId 惰性加载 /api/files/{id}（Bearer fetch → blob objectURL），刷新后图片
 * 气泡不再丢失（B6 消除）。fileId 缺席 = 存量行（登记限制仅对旧行生效——附件
 * 显示只剩正文，与旧形态一致）。
 */
export interface MessageAttachment {
  /** UploadAck.id（run 请求 attachments 引用键） */
  id: string;
  /** 原始文件名（UploadAck 无 name 字段——composer 从本地 File 快照） */
  name: string;
  mime: string;
  size: number;
  /** wire UploadAck.kind：1 图片 / 2 文档 / 3 文件 */
  kind: number;
  /** 本地 objectURL（composer 选文件时直读 File 生成，全部文件类型创建——图片
   * 预览缩略图 + 文档下载链接 <a download>；仅当轮有效，不指向 /api/files/{id}
   * ——该端点需 Bearer 头，img/a 无法携带。回放路径无本字段，经 fileId 惰性加载） */
  url?: string;
  /** attachments 行 UUID（期B B2 回放轻引用锚）：回放路径按此走 /api/files/{id}
   * Bearer fetch 重建图片气泡；当轮实时路径无此字段（本地 objectURL 已可用） */
  fileId?: string;
}

export interface MessageItem {
  kind: 'message';
  id: string;
  role: 'user' | 'assistant';
  text: string;
  streaming?: boolean;
  /** GOAL_COMPLETE 前缀待定期的原始累积（评审 I-4 流式专用内部态）：text_delta
   * 逐帧到达期间 text 显示剥离/隐藏后的结果，本字段保留原始拼接串供后续帧继续
   * 判定——不用 text 充当累积源（隐藏帧 text='' 会丢前缀信息）。前缀判定完成
   * （失配或完整命中剥离）即清空；run 收尾 endStreaming 兜底清理。 */
  prefixHold?: string;
  /** 用户消息附件（仅当轮实时显示；回放路径不携带，见 MessageAttachment 注释） */
  attachments?: MessageAttachment[];
  /** 发送时刻 ISO 8601（审计 P3 #22：实时=optimistic_user 落位时刻；回放=
   * 落库行 createdAt 原值）——轮次导航浮层 title 的时间段数据源 */
  timestamp?: string;
}

export interface ToolCallItem {
  kind: 'tool';
  id: string;
  callId: string;
  tool: string;
  // running：仅流式在途；ok/failed：终态；unknown：回放孤儿（call 行无配对
  // result——模型 outcome_unknown/异常中断），恒已结束，禁出现转圈 spinner；
  // held：确认挂起中间态（response status=confirmation_pending——审批回路等待
  // 用户决定，非工具失败；回放侧渲染中性"等待用户回答"，与 C2 流式豁免同源）；
  // aborted：真实中断终态（用户点打断/上游中断时收尾的 in-flight 调用——审计
  // P2 语义修正：此前一律落 held 呈"等待审批"，用户主动打断后卡面却写等待
  // 审批是误导；aborted 渲染中性灰"已中止"，held 仅保留给真审批挂起）
  status: 'running' | 'ok' | 'failed' | 'unknown' | 'held' | 'aborted';
  summary: string;
  // 工具参数 JSON 文本（回放填充；SSE started 无参数不填）——卡片据此派生
  // 语义标题（shell 命令 / 文件路径）
  args?: string;
  // 工具响应对象（回放填充——meta.response 原值；SSE tool_call_finished 只带
  // 200 字符截断 summary 不填）：卡片据此派生 shell exit 码徽标、write/edit_file
  // unified diff 视图、screenshot base64 图片（结构化能力面的唯一数据源）
  response?: unknown;
}

/**
 * 思考行（对齐参照实现 reasoning 行 Zkn/wOn/AOn）：时间线里的一等独立行——
 * 流式期「正在思考 <尾行 ticker>」，落定后「思考 持续了 N 秒」可展开看全文，
 * 可并入相邻工具的摘要组（参照 Vhn 分组：reasoning 行与可归类工具行连成一组）。
 * 行序与参照实现一致：思考块 → 其正文 / 工具行；模型交错输出（正文→思考→
 * 正文）时每段各成一行。实时（thinking_delta 落独立项）与回放（落库 thinking
 * 行 / codec 行思考 part 落独立项）同一行序。
 */
export interface ReasoningItem {
  kind: 'reasoning';
  id: string;
  text: string;
  /** 流式在途（思考增量持续到达） */
  streaming?: boolean;
  /** 思考时长（ms）：实时=首增量到正文/工具接管的差值；回放=上一落库行到本行
   *  的时间差估算；缺席=未知（「持续了几秒」） */
  durationMs?: number;
  /** 思考起点（ms）：实时侧计量字段（首增量时刻）——展开态的实时计时数据源 */
  startedAt?: number;
}

/** 分隔条项（compacted / model_switched——回放补全，流式 compacted 同形态）。 */
export interface DividerItem {
  kind: 'divider';
  id: string;
  variant: 'compacted' | 'model_switched';
  from?: string;
  to?: string;
}

/**
 * 交互生命周期卡（utils/interaction.InteractionItem 再导出为 UiItem 成员）：
 * ask_user 提问 / shell 审批的单一生命周期卡——tool_call 业务卡、tool_result 回填、
 * approval_requested 审批行三处证据按 callId 聚合（三件套散落终结），pending 交互
 * 态由渲染层经等待表/实时挂起标注（withInteractionPending）。
 */
export type { InteractionItem };

export interface ErrorItem {
  kind: 'run_error';
  id: string;
  envelope: ErrorEnvelope;
}

/** 产物卡项（审计 P2 + 后端联动批 4）：实时/回放同源承载。
 * - 实时：`artifact_created` SSE 事件落卡；
 * - 回放：transcript ARTIFACT 行 meta（{path, digest, mime, size, fileId}）重建
 *   同形项（回放行无 objectKey，filename 由 path 末段派生；fileId 缺席 = 旧行
 *   回落纯展示卡）。
 * 预览/下载通道统一走 /api/files/{id}（Bearer fetch blob——见 utils/useAttachmentBlob）。 */
export interface ArtifactItem {
  kind: 'artifact';
  id: string;
  /** 对象存储 key（uploads/{tenant}/{user}/... 末段为安全化文件名） */
  objectKey: string;
  /** 内容摘要（SHA-256 hex——完整性标识） */
  digest: string;
  /** 安全化文件名（后端联动批 4：wire 事件扩展——filename/mime/size/fileId）*/
  filename?: string;
  /** magic sniff mime（image/* 前端内联预览分流） */
  mime?: string;
  /** 字节数 */
  size?: number;
  /** attachments 行 UUID（/api/files/{id} 读取端点寻址键——Bearer fetch blob
   * 预览/下载；缺席 = 旧事件形态无下载通道） */
  fileId?: string;
  /** 产物来源锚（item 331 UX 329 P-A 分流）：G7 attachments.origin 单源透出——
   *  2=vision 交付物 / 3=workspace 抄送 / 4=框架桥（后两者=过程产物，不进恒显区
   *  与 turn 产物条）；1=upload 不走本事件；0/缺席=存量行（迁移 DEFAULT、旧服务端
   *  事件缺席字段、回放行 meta 无 origin）——按 D-329-5 现行为兜底全量呈现。
   *  判定单源 utils/attachmentView.isProcessOrigin（数值契约 ORIGIN_* 对齐） */
  origin?: number;
}

/**
 * 轮次头（对齐参照实现 Z3）：run 段落的可见性边界行——每轮 run 一个头
 * （border-b 分隔线 + 状态文案），中断轮与正常轮从此视觉可辨（run 边界不再
 * 不可见）。状态机：running=工作中 / done+durationMs=已工作 {duration} /
 * interrupted=已停止（真实中断与错误收尾）/ plain=已处理（无时长可计）/
 * awaiting_subagents=子任务运行中（D-6 派生态——落库/事件面恒写 done，呈现层
 * 按段内 start_subagent 卡 ∩ 快照表非终态派生升级，wire 零改动不 bump 协议；
 * 子任务收敛后派生自动回落 done）。
 * startedAt 为实时侧内部计量字段（Date.now() 起点——durationMs 在终态落定时
 * 一次性计算，不逐秒重渲染整列表）。
 */
export interface TurnHeadItem {
  kind: 'turn_head';
  id: string;
  state: 'running' | 'done' | 'interrupted' | 'plain' | 'awaiting_subagents';
  /** 已工作时长（ms）：回放 = run 起止行 createdAt 差；实时 = 终态时 startedAt 差 */
  durationMs?: number;
  /** 实时侧计量起点（reducer 内部字段——渲染不消费） */
  startedAt?: number;
  /** 来源标注（通知续跑轮——隐式头从通知行解析）：状态头呈现「✓ 名称 ·
   *  已工作 N 秒」（参照实现 backgroundResult 轮标题头承载来源——通知条目行
   *  撤下消息流，来源/状态变化由活动面板承载） */
  source?: { name: string; status: string };
  /** 同批来源组（连续通知轮的展示归组——用户裁定：同批完成的子代理先成组
   *  排开，主回答收尾在后）：状态头纵向堆叠多行 ✓ 来源，每行带各自的
   *  状态/时长；第一条承载折叠开合（state 联合与头部一致——归组头取自
   *  TurnHeadItem.state 全集，notice 轮实际只产 done/running/plain） */
  sources?: {
    name: string;
    status: string;
    state: 'running' | 'done' | 'interrupted' | 'plain' | 'awaiting_subagents';
    durationMs?: number;
  }[];
}

export type UiItem =
  | MessageItem
  | ReasoningItem
  | ToolCallItem
  | DividerItem
  | InteractionItem
  | ErrorItem
  | ArtifactItem
  | TurnHeadItem;

// board 通知信号（登记项 3）：最近一条 BoardMessageArrived 的摘要——board 定位
// 是纯后台智能体协作调度（不做板 UI 与只读端点），前端仅消费"有板消息到达"的
// 提示信号（新通知整体替换旧通知；preview 服务端已 1024B clip，SSE 不透原文）。
// arrivedAt 为前端 reducer 收到时刻（wire 变体无时间字段）
export interface BoardNotice {
  fromSession: string;
  channel: string;
  preview: string;
  arrivedAt: string;
}

export interface ChatState {
  items: UiItem[];
  running: boolean;
  // 回放装载标记（骨架屏）：false=GET events 请求期（MessageList 渲染脉冲骨架）；
  // true=装载终态（成功与失败都置位，失败面看 loadFailed）
  loaded: boolean;
  // 装载失败标记：true 且 items 空 → 错误横幅（对齐 run_error 横幅样式）
  loadFailed: boolean;
  // 活跃 run 幂等键：审批等反向 REST（POST /runs/{id}/approve）的寻址来源
  activeRunId: string | null;
  // 归一点在 reducer：wire 生成物 context_usage 的 used/window 为 bigint，Number()
  // 转 number 后入 UI 状态，UsageBar 直接消费。breakdown 为七桶字符分解（容量面板
  // 分项彩色占比行数据源）；空数组 = 本 run 未测量（旧会话/测量缺席）→ 只显总量条
  usage: { used: number; window: number; breakdown: UsageBreakdownItem[] } | null;
  // callId = SSE functionCallId（审批寻址统一键）：approve 回填以此寻址桥登记的
  // pending；runId 仅作展示关联（终审 F1 修复——此前只能以 runId 寻址，后端查无
  // pending 落 4101 假回执，桥超时 Deny）
  pendingApproval: { runId: string; callId: string; tool: string; preview: string } | null;
  // steer 内联提示（steer_accepted 消费）：3 秒自动消退，计时与消账在组件侧
  steerNote: { id: string; text: string } | null;
  // goal 状态卡数据源（Task 10）：GET 回读装载（goal_loaded）+ SSE 实时刷新
  //（goal_updated 整体替换快照）。goals 表是唯一事实源，goal 事件不落
  // session_events——重进会话经 GET 回读重建，SSE 只承担增量推送
  goal: GoalSnapshot | null;
  boardNotice: BoardNotice | null;
  // 子代理状态卡数据源（subagent P3 Task 6）：GET 回读装载（subagents_loaded）
  // + SSE 三变体按 id upsert。launches+adk_runs 是唯一事实源，subagent 事件
  // 不落 session_events——重进会话经 GET 回读重建，SSE 只承担增量推送
  subagents: Record<string, SubagentSnapshot>;
}

export const initialChatState: ChatState = {
  items: [],
  running: false,
  loaded: false,
  loadFailed: false,
  activeRunId: null,
  usage: null,
  pendingApproval: null,
  steerNote: null,
  goal: null,
  boardNotice: null,
  subagents: {},
};

let seq = 0;
function nextId(prefix: string): string {
  seq += 1;
  return `${prefix}-${seq}`;
}

// run 挂起收尾的终态标记（C2 修复）：与 wire crate 的 RUN_HELD_REASON 常量同源
// 对齐（"等待审批确认"）。挂起形态复用 run_interrupted 终态（框架确认事件同时置
// interrupted），但审批卡与等待表条目必须存活到回填后的 resume run——只有真实
// 中断（用户取消/上游中断）才清卡。
export const RUN_HELD_REASON = '等待审批确认';

/**
 * 无人值守机制行剥离（追加批 B；R2-I1 扩展校验轮形态）：goal worker 的内部
 * 机制 user turn 直出会以 user 气泡泄漏机制文本。两类形态分治：
 * - 续跑指令（"[Unattended continuation] Continue pursuing..." 续跑指令 + token
 *   记账 + 完成协议说明，真机受影响会话 01a25550 等三例）：识别前缀取
 *   `Objective: ` 行的目标文本呈现——"这轮在追什么目标"的可见性保留；进度/
 *   协议等机制段不外显。返回空串 = 无可呈现内容（指令行缺 Objective 段的格式
 *   漂移防御——机制行整行不渲染，绝不泄漏原文）。
 * - 校验轮指令（"[Unattended verification round] ..."，F1 引入）：独立判定
 *   步骤的复核 prompt（复核指令 + 预算态 + GOAL_VERDICT 协议说明）——Objective
 *   与上一执行轮相同（渲染即重复无新信息），判定语义由其后 assistant 的
 *   GOAL_VERDICT 行承载，整行剥离不渲染（R2-I1 裁量）。
 * 非机制行原样返回（普通用户输入零影响）。
 */
export function stripUnattendedDirective(text: string): string {
  // 校验轮 prompt（R2-I1）：整行剥离——回放侧经"无可呈现内容不渲染"路径跳过
  if (text.startsWith('[Unattended verification round]')) return '';
  if (!text.startsWith('[Unattended continuation]')) return text;
  // Objective 段捕获（评审 M-2 顺手修）：objective 直插不转义换行（continuation
  // prompt 侧事实），多行目标此前被单行 `.+` 截断为首行。改跨行捕获至下一机制段
  // 头（Progress/Previous round result/If the objective——continuation_prompt 的
  // 段落锚白名单）或文本尾，trim 收尾去段落间空白。
  const m = text.match(
    /^Objective: ([\s\S]+?)(?=\n(?:Progress:|Previous round result:|If the objective)|(?![\s\S]))/m,
  );
  return m?.[1]?.trim() ?? '';
}

/** 模型显式完成协议前缀（goal 无人值守轮）——与后端 goal crate lifecycle 的
 * GOAL_COMPLETE_PREFIX 常量同源字面量（前端无共享通道，注释锚定）。 */
export const GOAL_COMPLETE_PREFIX = 'GOAL_COMPLETE:';

/** 协议前缀检测规范化（Q4 放宽）：trim 前导空白 + 剥 markdown 加粗包裹
 * （**GOAL_COMPLETE:** 变体——开闭两侧 **）+ 大小写不敏感（goal_complete:）。
 * 保守方向不变——仍锚定文本开头，不做全文搜索。 */
const GOAL_COMPLETE_DETECT = /^\s*\*{0,2}\s*goal_complete:\s*\*{0,2}\s*/i;

/**
 * GOAL_COMPLETE 协议前缀剥离（评审 I-4；Q4 检测放宽）：goal 无人值守轮模型
 * 宣告文本以 "GOAL_COMPLETE: " 开头（continuation_prompt 的 MUST 指令），经
 * Runner 落库 assistant 行（回放）与 text_delta 实时流式双通道原样呈现给用户
 * ——机器协议文本泄漏。剥前缀后的剩余文本即一句话摘要（宣告语义保留）；非前缀
 * 文本原样返回（协议前缀是保留字面量，普通 assistant 内容零影响）。放宽面：
 * 大小写变体与 ** 加粗包裹（模型偶发不守指令形态）同口径剥。
 */
export function stripGoalCompletePrefix(text: string): string {
  const m = text.match(GOAL_COMPLETE_DETECT);
  if (!m) return text;
  return text.slice(m[0].length).trimStart();
}

/** 校验轮判定协议前缀（F1；R2-I1 前端剥离面）——与后端 goal crate lifecycle
 * 的 GOAL_VERDICT_PREFIX 常量同源字面量（前端无共享通道，注释锚定）。 */
export const GOAL_VERDICT_PREFIX = 'GOAL_VERDICT:';

/** 协议前缀检测规范化（GOAL_VERDICT，与后端 goal_verdict 容错面对齐）：trim
 * 前导空白 + 剥代码栅栏（``` 模型偶发包裹——后端 trim_matches('`') 同口径）+
 * 剥 markdown 加粗（**GOAL_VERDICT:** 变体）+ 大小写不敏感。保守方向不变——
 * 仍锚定文本开头，不做全文搜索。 */
const GOAL_VERDICT_DETECT = /^\s*`{0,3}\s*\*{0,2}\s*goal_verdict:\s*\*{0,2}\s*/i;

/** 判定词族（后端 goal_verdict 同源白名单）：前缀后继首个 token 是协议判定词
 * （complete/incomplete 变体），机器文本非人类可读内容，随前缀一并剥。词边界
 * \b 防截断误吞（completedxyz 不算）。数组为正则与流式待定判定的单一事实源。 */
const GOAL_VERDICT_WORDS = ['not_completed', 'not_complete', 'completed', 'incomplete', 'complete'];

const GOAL_VERDICT_WORD = new RegExp(
  `^(?:${GOAL_VERDICT_WORDS.join('|')})\\b[\\s,.:;，。：；]*`,
  'i',
);

/**
 * GOAL_VERDICT 协议前缀剥离（R2-I1）：校验轮（F1，verify_every_rounds 默认 5
 * 即触发）assistant 应答 `GOAL_VERDICT: complete/incomplete 一句话理由` 经
 * Runner 落库 assistant 行（回放通道）与 text_delta（实时流式，防御性同构——
 * 当前 forwarder 不转发文本类变体）双通道呈现——协议前缀与判定词是机器文本，
 * 剥后剩余一句话理由呈现（宣告语义保留）；纯判定行（剥后空）经空气泡守卫
 * 不渲染。非前缀文本原样返回（保留字面量，普通 assistant 内容零影响）。
 */
export function stripGoalVerdictPrefix(text: string): string {
  const m = text.match(GOAL_VERDICT_DETECT);
  if (!m) return text;
  return text.slice(m[0].length).replace(GOAL_VERDICT_WORD, '').trimStart();
}

/**
 * goal 协议前缀统一剥离（保留字族，I-4 GOAL_COMPLETE + R2-I1 GOAL_VERDICT）：
 * 两个前缀在第 6 字符分叉（C/V）互斥，先试 GOAL_COMPLETE 再试 GOAL_VERDICT。
 * 流式与回放双通道同函数同口径（单一实现防漂移）。
 */
export function stripGoalProtocolPrefix(text: string): string {
  const viaComplete = stripGoalCompletePrefix(text);
  if (viaComplete !== text) return viaComplete;
  return stripGoalVerdictPrefix(text);
}

/**
 * 流式期前缀待定判定（保留字族）：累积文本规范化后是任一协议前缀的真前缀
 * （含前缀本身）→ true——协议字符仍在逐帧成形，显示为空串防逐字符闪现
 * （GOAL_/GOAL_C/GOAL_V 共享前缀段两族同隐藏）；GOAL_VERDICT 判定词成形期
 * （前缀已完整、判定词是白名单词的真前缀——complete 的 comp 帧）同隐藏。
 * 一旦超出（失配或带正文）按 stripGoalProtocolPrefix 剥离/原样显示。
 */
function isPendingGoalProtocolPrefix(text: string): boolean {
  const norm = text.replace(/^\s*\*{0,2}\s*/, '').toLowerCase();
  if (
    GOAL_COMPLETE_PREFIX.toLowerCase().startsWith(norm) ||
    GOAL_VERDICT_PREFIX.toLowerCase().startsWith(norm)
  ) {
    return true;
  }
  // 冒号后空白/分隔符归一（对齐 GOAL_VERDICT_DETECT 的 \s* 剥离——norm 是原始
  // 累积小写，不经 detect 正则的冒号后空白吞噬）
  const rest = norm.slice(GOAL_VERDICT_PREFIX.length).replace(/^[\s,.:;，。：；]+/, '');
  return (
    norm.startsWith(GOAL_VERDICT_PREFIX.toLowerCase()) &&
    GOAL_VERDICT_WORDS.some((w) => w.startsWith(rest))
  );
}

/**
 * approval_requested → 交互生命周期卡 upsert（实时单卡化核心；item 337 B2 起
 * 导出——子会话面板流 upsertToolEvent 同源复用，面板与父消息流同构）：
 * - 命中既有 tool 卡（started 先于审批到达的正常序）→ 原位转换为 interaction
 *   held 卡（保留 id/args/工具名——卡片位置与身份稳定，不产生第二张卡）；
 * - 命中既有 interaction 卡 → 补齐 prompt 证据（新鲜 preview），已乐观落定的
 *   settled 决定保留（决定已送出不可回退），未决的回退 held 等待态（resume
 *   未决重派再次挂起的回环）；
 * - 无任何卡（重启后恢复流/事件缺失）→ 追加 held 卡（等待表标注后呈交互态）。
 */
export function upsertInteractionItem(
  items: UiItem[],
  event: Extract<SseEvent, { type: 'approval_requested' }>,
): UiItem[] {
  const idx = items.findIndex(
    (it) => (it.kind === 'tool' || it.kind === 'interaction') && it.callId === event.functionCallId,
  );
  const prompt = extractPrompt(event.tool, event.preview);
  if (idx === -1) {
    return items.concat({
      kind: 'interaction',
      id: nextId('ix'),
      callId: event.functionCallId,
      tool: event.tool,
      type: interactionTypeOf(event.tool),
      phase: 'held',
      question: prompt.question,
      command: prompt.command,
      decision: null,
      answer: '',
      resultSummary: '',
      resultIsError: false,
      args: event.preview,
      // 「总是允许」前缀建议（后端联动批 1）：SSE 事件下发透传（offered-only
      // 单一权威；空数组 = 词法失格/denylist/非 shell——记住入口不渲染）
      suggestions: event.suggestions ?? [],
    });
  }
  const target = items[idx];
  if (!target || (target.kind !== 'interaction' && target.kind !== 'tool')) return items;
  const next: InteractionItem =
    target.kind === 'interaction'
      ? {
          ...target,
          question: target.question || prompt.question,
          command: target.command || prompt.command,
          phase: target.decision ? target.phase : 'held',
        }
      : {
          kind: 'interaction',
          id: target.id,
          callId: target.callId,
          tool: target.tool,
          type: interactionTypeOf(event.tool),
          phase: 'held',
          question: prompt.question,
          command: prompt.command,
          decision: null,
          answer: '',
          resultSummary: '',
          resultIsError: false,
          args: target.args ?? event.preview,
          suggestions: event.suggestions ?? [],
        };
  const out = items.slice();
  out[idx] = next;
  return out;
}

/**
 * tool_call_finished → 交互卡终局落定（实时侧与回放 decisionOfResponse 同源；
 * item 337 B2 起导出——子会话面板流 upsertToolEvent 同源复用）：
 * summary 可解析为响应对象 → 结构化判定（回放同口径）；截断解析失败 → 挂起子串
 * 与拒绝标记文本兜底；都未命中 → 保留已乐观落定的决定，仅补结果摘要（SSE
 * summarize 是 200 字符截断串——回答正文以提交时的乐观回显为准）。
 */
export function settleInteractionFromSummary(
  item: InteractionItem,
  event: Extract<SseEvent, { type: 'tool_call_finished' }>,
): InteractionItem {
  const parsed = parseSummaryResponse(event.summary);
  if (parsed !== null) {
    // 拒绝固定文案（前端拒绝按钮走后端 approve 通道 ok 回执）的 denied 判定
    // 下沉在 decisionOfResponse——回放与实时同一处识别，灰显口径不会两源漂移
    const d = decisionOfResponse(item.tool, parsed);
    if (!d.pending) {
      return {
        ...item,
        phase: 'settled',
        decision: d.decision,
        answer: d.answer || item.answer,
        resultSummary: d.resultSummary,
        resultIsError: d.resultIsError,
      };
    }
    // 挂起响应（resume 未决重派再停靠）——已乐观落定保留，未决回退等待态
    return { ...item, phase: item.decision ? item.phase : 'held' };
  }
  if (isConfirmationPendingSummary(event.summary)) {
    return { ...item, phase: item.decision ? item.phase : 'held' };
  }
  if (deniedByText(event.summary)) {
    return {
      ...item,
      phase: 'settled',
      decision: 'denied',
      resultSummary: event.summary,
      resultIsError: true,
    };
  }
  return {
    ...item,
    resultSummary: item.resultSummary || event.summary,
    resultIsError: event.isError || item.resultIsError,
  };
}

/**
 * 流式在途的思考行落定（时长定格——思考行「持续了 N 秒」的数据源）：仍在思考
 * （streaming 且有起点）的行记 now − 起点；无在途思考返回同一数组引用。
 */
function settleReasoning(items: UiItem[], now: number): UiItem[] {
  let out: UiItem[] | null = null;
  items.forEach((it, i) => {
    if (it.kind !== 'reasoning' || !it.streaming) return;
    if (!out) out = items.slice();
    out[i] = {
      ...it,
      streaming: false,
      durationMs: it.startedAt === undefined ? it.durationMs : Math.max(0, now - it.startedAt),
    };
  });
  return out ?? items;
}

/** 流式正文行落定：typing 光标与 streaming 态收口 + prefixHold 兜底清理。 */
function settleMessage(it: MessageItem): MessageItem {
  const { prefixHold, ...rest } = it;
  // prefixHold 兜底清理（评审 I-4）：流终仍停前缀待定期（断流边缘）时以原始
  // 累积落定显示——未成形前缀无从可靠剥离，原文诚实呈现劣于空气泡；常态
  // （判定完成）hold 已清空，text 即最终文本
  return { ...rest, text: prefixHold ?? rest.text, streaming: false };
}

/**
 * 流式在途的正文行落定：思考块在正文之后开始时，该正文行就此结束——其后是
 * 新的一行（参照实现行序：思考块 / 正文段各成一行，交错输出不并入同一行）。
 * 空正文的前缀待定行（无 text）不动——它还在累积协议前缀判定。
 */
function settleStreamingMessages(items: UiItem[]): UiItem[] {
  let out: UiItem[] | null = null;
  items.forEach((it, i) => {
    if (it.kind !== 'message' || !it.streaming || !it.text) return;
    if (!out) out = items.slice();
    out[i] = settleMessage(it);
  });
  return out ?? items;
}

function endStreaming(items: UiItem[], opts?: { markAborted?: boolean }): UiItem[] {
  // run 收尾统一落定：流式正文行 / 在途思考行收口——与回放回放形态同形
  // （思考是独立行，实时与回放同一行序）
  return settleReasoning(items, Date.now()).map((it) => {
    if (it.kind === 'message' && it.streaming) return settleMessage(it);
    // 停靠/中断落定（真机"同时转圈"根因）：run 收尾时 in-flight 工具卡不得保持
    // running 渐变（与审批条/思考旁注并存呈假活动）——落 held 中性态；恢复轮
    // RESUME HELD CALLS 重派时经 tool_call_started 按 callId upsert 重激活。
    // 真实中断（markAborted——run_interrupted 且 reason 非审批挂起标记）落
    // aborted 终态：用户主动打断后卡面写"等待审批"是语义误导（审计 P2），
    // held 仅保留给真审批挂起（挂起收尾复用 run_interrupted 的 C2 通道）
    if (it.kind === 'tool' && it.status === 'running') {
      return { ...it, status: opts?.markAborted ? ('aborted' as const) : ('held' as const) };
    }
    return it;
  });
}

/**
 * 最后一个未终结轮次头的下标（实时侧轮次头收敛寻址）：从流末向前找最近一个
 * turn_head——running 即未终结（返回下标），否则 -1（最后一段已终结，新 run
 * 开新头）。轮次头只开在流末（run_started 时 push），不存在中间开头的悬挂态。
 */
function lastOpenTurnHeadIdx(items: UiItem[]): number {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it?.kind === 'turn_head') return it.state === 'running' ? i : -1;
  }
  return -1;
}

/** 子代理快照按 id upsert（SSE 四变体与单代理取消回包共用——形态重构批：
 * POST cancel 落账回包是空闲会话页唯一即时刷新路径，与 GET 回读/SSE 推送
 * 同值幂等，非本地猜测回写）。 */
function upsertSubagent(state: ChatState, subagent: SubagentSnapshot): ChatState {
  return { ...state, subagents: { ...state.subagents, [subagent.id]: subagent } };
}

export function applySseEvent(state: ChatState, event: SseEvent): ChatState {
  switch (event.type) {
    case 'run_started': {
      // 轮次头（对齐参照实现 Z3）：新 run 开轮即插头；最后一段头仍 running
      // （审批挂起续跑的 resume run）则复用不重插——一轮一头
      const openIdx = lastOpenTurnHeadIdx(state.items);
      const items =
        openIdx !== -1
          ? state.items
          : state.items.concat({
              kind: 'turn_head',
              id: nextId('th'),
              state: 'running' as const,
              startedAt: Date.now(),
            });
      return { ...state, running: true, activeRunId: event.runId, items };
    }
    case 'text_delta': {
      // 正文到达 = 思考结束：在途思考行落定（时长定格）。尾行是流式正文（同一
      // 正文段续流）→ 追加；否则新开正文行——思考块之后的正文是新的一行（参照
      // 实现行序：思考块 / 正文段各成一行，交错输出不并入同一行，实时与回放同形）
      const baseItems = settleReasoning(state.items, Date.now());
      const last = baseItems[baseItems.length - 1];
      // GOAL 协议前缀处理（评审 I-4 GOAL_COMPLETE + R2-I1 GOAL_VERDICT 保留字族）：
      // 原始累积存 prefixHold（text 在隐藏帧会被清空不能当累积源），待定期显示
      // 空串（协议字符不逐帧闪现），完整前缀命中即剥前缀显摘要/理由；失配清
      // hold 原样显示
      if (last && last.kind === 'message' && last.role === 'assistant' && last.streaming) {
        const raw = (last.prefixHold ?? last.text) + event.delta;
        if (isPendingGoalProtocolPrefix(raw)) {
          // 仍在待定期（真前缀/完整前缀刚成形）：隐藏显示，原始累积入 hold
          const items = baseItems.slice(0, -1).concat({ ...last, text: '', prefixHold: raw });
          return { ...state, items };
        }
        // 判定完成（失配原样 / 完整命中剥离）：清 hold，text 即最终显示文本
        const items = baseItems
          .slice(0, -1)
          .concat({ ...last, text: stripGoalProtocolPrefix(raw), prefixHold: undefined });
        return { ...state, items };
      }
      const raw = event.delta;
      const items = baseItems.concat(
        isPendingGoalProtocolPrefix(raw)
          ? {
              kind: 'message',
              id: nextId('m'),
              role: 'assistant',
              text: '',
              streaming: true,
              prefixHold: raw,
            }
          : {
              kind: 'message',
              id: nextId('m'),
              role: 'assistant',
              text: stripGoalProtocolPrefix(raw),
              streaming: true,
            },
      );
      return { ...state, items };
    }
    case 'thinking_delta': {
      // 思考是时间线的独立行：尾行是在途思考行 → 同一思考块增量续接；否则新开
      // 一行（其前的流式正文行就此落定——交错输出各段各成一行，参照实现行序）
      const last = state.items[state.items.length - 1];
      if (last?.kind === 'reasoning' && last.streaming) {
        const items = state.items.slice(0, -1).concat({ ...last, text: last.text + event.delta });
        return { ...state, items };
      }
      const items = settleStreamingMessages(state.items).concat({
        kind: 'reasoning',
        id: nextId('r'),
        text: event.delta,
        streaming: true,
        startedAt: Date.now(),
      });
      return { ...state, items };
    }
    case 'tool_call_started': {
      // 已有正文的 streaming message 落定：正文流结束、工具接管——正文气泡的
      // typing 光标与 streaming 态随正文终结（否则前轮正文穿过工具执行期与下一
      // 轮思考期停留 streaming，呈"仍在打字"假活动）。工具接管同样是思考结束：
      // 在途思考行落定（时长定格，思考行不再呈"正在思考"）
      const settled = settleReasoning(state.items, Date.now());
      const baseItems = settled.some((it) => it.kind === 'message' && it.streaming && it.text)
        ? settled.map((it) =>
            it.kind === 'message' && it.streaming && it.text ? settleMessage(it) : it,
          )
        : settled;
      const base = { ...state, items: baseItems };
      // 按 callId upsert：恢复轮 RESUME HELD CALLS 重派挂起调用时，先落定的
      // held/unknown 卡重激活回 running（否则重派产生重复卡/死卡）。
      // 交互生命周期卡（interaction）不回退 running 工具卡：重派是同一调用的
      // 消费轮——卡保持当前生命周期形态（pending 交互/held 等待/已乐观落定的
      // settled），终局由随后的 tool_call_finished 承载
      const idx = baseItems.findIndex(
        (it): it is Extract<UiItem, { kind: 'tool' }> =>
          it.kind === 'tool' && it.callId === event.callId,
      );
      const target = idx !== -1 ? baseItems[idx] : undefined;
      if (target !== undefined && target.kind === 'tool') {
        const items = baseItems.slice();
        items[idx] = { ...target, status: 'running', summary: '' };
        return { ...base, items };
      }
      if (baseItems.some((it) => it.kind === 'interaction' && it.callId === event.callId)) {
        return base;
      }
      return {
        ...base,
        items: baseItems.concat({
          kind: 'tool',
          id: nextId('t'),
          callId: event.callId,
          tool: event.tool,
          status: 'running',
          summary: '',
        }),
      };
    }
    case 'tool_call_finished': {
      const items = state.items.map((it) => {
        if (it.kind !== 'tool' && it.kind !== 'interaction') return it;
        if (it.callId !== event.callId) return it;
        if (it.kind === 'tool') {
          // 确认挂起响应（实时 held 判定，回放 isConfirmationPendingResponse 同口径）：
          // 等待用户决定语义而非工具失败/成功——落 held 中性态（审批等待期不呈
          // 假活动；决定经 approval_requested 转换为交互生命周期卡）
          // 中断未知响应（response.status=outcome_unknown，adk-runner
          // answer_interrupted 口径）：run 被取消时 in-flight 调用的补发回执——
          // 落 aborted 中性终态（审计 P2：不打 ✓ 成功暗示，"已中止"pill）
          const status = isConfirmationPendingSummary(event.summary)
            ? ('held' as const)
            : isOutcomeUnknownResponse(event.response)
              ? ('aborted' as const)
              : event.isError
                ? ('failed' as const)
                : ('ok' as const);
          return {
            ...it,
            status,
            summary: event.summary,
            // response 原值实时可得（SSE 事件扩展——实时态工具卡结构化渲染：
            // write/edit_file diff 红绿视图、shell exit 码徽标、screenshot 图片，
            // 与回放 meta.response 同源同值）
            response: event.response,
          };
        }
        return settleInteractionFromSummary(it, event);
      });
      return { ...state, items };
    }
    case 'approval_requested': {
      // 停靠落定（真机"同时转圈"根因）：审批等待期任何 in-flight 工具卡都不是
      // 运行态——交互生命周期卡承载等待（恢复轮 RESUME HELD CALLS 重派时经
      // started upsert 保持形态，终局由 finished 落定）
      const items = upsertInteractionItem(state.items, event);
      return {
        ...state,
        items,
        pendingApproval: {
          runId: event.runId,
          callId: event.functionCallId,
          tool: event.tool,
          preview: event.preview,
        },
      };
    }
    case 'approval_resolved': {
      // 审批/ask 等待项终态（用户回填成功即发；"timeout" 为旧 TTL 语义存量行）：
      // 交互卡按 outcome 落定（approved=已允许 / denied=已拒绝 / answered=已回答
      // ——不再回退 held 误导态）；pendingApproval 同步清理（等待表行已消费，恢复
      // 拉取自然归空——本地即时清防重复寻址）。已乐观落定的卡不动（乐观决定优先，
      // 摘要随后由 resume run 的 tool_call_finished 真实结果覆写）
      const s = settledOfOutcome(event.outcome, event.tool, '');
      const items = state.items.map((it) =>
        it.kind === 'interaction' &&
        it.callId === event.functionCallId &&
        (it.phase === 'pending' || it.phase === 'held')
          ? {
              ...it,
              phase: 'settled' as const,
              decision: s.decision,
              answer: s.answer || it.answer,
              resultSummary: it.resultSummary || s.resultSummary,
              resultIsError: s.resultIsError,
            }
          : it,
      );
      return {
        ...state,
        items,
        pendingApproval:
          state.pendingApproval?.callId === event.functionCallId ? null : state.pendingApproval,
      };
    }
    case 'context_usage':
      // 七桶分解整体替换（run 内每帧携带同一测量快照——幂等覆盖）；bigint 归一
      return {
        ...state,
        usage: {
          used: Number(event.used),
          window: Number(event.window),
          breakdown: (event.breakdown ?? []).map((b) => ({
            source: b.source,
            chars: Number(b.chars),
          })),
        },
      };
    case 'goal_updated':
      // goal 状态卡实时刷新（无人值守轮状态机推送；快照整体替换——
      // tokensUsed/tokenBudget 的 bigint 归一由 GoalCard 消费侧承担）
      return { ...state, goal: event.goal };
    case 'board_message_arrived':
      // board 通知信号（登记项 3）：最近一条整体替换——提示条只展示最新一条；
      // arrivedAt 为 reducer 收到时刻（wire 变体无时间字段，ISO 8601 供展示）
      return {
        ...state,
        boardNotice: {
          fromSession: event.fromSession,
          channel: event.channel,
          preview: event.preview,
          arrivedAt: new Date().toISOString(),
        },
      };
    case 'subagent_started':
    case 'subagent_running':
    case 'subagent_waiting_approval':
    case 'subagent_finished': {
      // 子代理状态卡增量刷新（协议 v4 三变体 + v6 running 转换——按 id upsert，
      // 零消息流侵入；终态徽标由快照 status 承载，前端无推断）。running 转换
      // （后端 worker claim 时点）补齐排队卡跳"运行中"的链路：started(queued)
      // 与 finished 之间不再空窗——快照 status 幂等 upsert，无单调依赖。同款
      // 裁决：launches+adk_runs 事实源，重进经 GET 回读（subagents_loaded）
      return upsertSubagent(state, event.subagent);
    }
    case 'context_compacted':
      // 上下文压缩：居中分隔条（回放 compacted 行同形态——不再只靠 UsageBar）
      return {
        ...state,
        items: state.items.concat({
          kind: 'divider',
          id: nextId('d'),
          variant: 'compacted',
        }),
      };
    case 'artifact_created':
      // 产物卡落卡（审计 P2 + 后端联动批 4 元信息扩展）：发送方已装配（写文件
      // 工具成功响应产物桥抄送下发）——filename/mime/size/fileId 承载卡片渲染
      // 与下载通道（objectKey 保留存储坐标锚）；origin=item 331 分流锚（实时
      // 事件 TS 契约必填 number，滚动升级窗旧服务端缺席运行时 undefined——
      // 分流谓词按缺席=存量兜底全量呈现）
      return {
        ...state,
        items: state.items.concat({
          kind: 'artifact',
          id: nextId('a'),
          objectKey: event.objectKey,
          digest: event.digest,
          filename: event.filename,
          mime: event.mime,
          size: Number(event.size ?? 0),
          fileId: event.fileId,
          origin: event.origin,
        }),
      };
    case 'steer_accepted':
      // steer 注入确认：composer 上方轻量内联提示（3 秒自动消退，组件侧计时消账）
      return {
        ...state,
        steerNote: { id: nextId('s'), text: event.note },
      };
    case 'run_finished': {
      // 轮次头落终态：done + 已工作时长（startedAt 一次性结算——不逐秒重渲染）
      const openIdx = lastOpenTurnHeadIdx(state.items);
      const settled =
        openIdx !== -1
          ? state.items.map((it, i) =>
              i === openIdx && it.kind === 'turn_head'
                ? {
                    ...it,
                    state: 'done' as const,
                    durationMs: Math.max(0, Date.now() - (it.startedAt ?? Date.now())),
                  }
                : it,
            )
          : state.items;
      return {
        ...state,
        running: false,
        activeRunId: null,
        items: endStreaming(settled),
        pendingApproval: null,
      };
    }
    case 'run_error': {
      // 轮次头随错误收尾落 interrupted（已停止——与真实中断同档，对齐参照实现
      // 终态文案「已停止」）
      const openIdx = lastOpenTurnHeadIdx(state.items);
      const base =
        openIdx !== -1
          ? state.items.map((it, i) =>
              i === openIdx && it.kind === 'turn_head'
                ? { ...it, state: 'interrupted' as const }
                : it,
            )
          : state.items;
      const items = endStreaming(base).concat({
        kind: 'run_error',
        id: nextId('e'),
        envelope: event.envelope,
      });
      return {
        ...state,
        running: false,
        activeRunId: null,
        items,
        pendingApproval: null,
      };
    }
    case 'run_interrupted': {
      // 轮次头：真实中断（reason 非审批挂起标记）落 interrupted；挂起收尾不终结
      // （resume run 的 run_started 复用——同轮延续）
      const realAbort = event.reason !== RUN_HELD_REASON;
      const openIdx = lastOpenTurnHeadIdx(state.items);
      const base =
        realAbort && openIdx !== -1
          ? state.items.map((it, i) =>
              i === openIdx && it.kind === 'turn_head'
                ? { ...it, state: 'interrupted' as const }
                : it,
            )
          : state.items;
      return {
        ...state,
        running: false,
        activeRunId: null,
        // 真实中断（reason 非审批挂起标记）in-flight 工具卡落 aborted 终态；
        // 挂起收尾（reason=RUN_HELD_REASON，wire RUN_HELD_REASON 对齐）保持 held
        items: endStreaming(base, {
          markAborted: realAbort,
        }),
        // 挂起等待审批的收尾（reason=RUN_HELD_REASON，wire RUN_HELD_REASON 对齐）
        // 不清卡：审批卡存活到回填后的 resume run；真实中断（用户取消/上游中断）
        // 仍然清卡（后端已随非挂起收尾清空等待表，留卡只会 4101）
        pendingApproval: event.reason === RUN_HELD_REASON ? state.pendingApproval : null,
      };
    }
    default:
      return state;
  }
}

/** meta.args（业务行对象/字符串）归一为 JSON 文本（展示派生消费）。 */
function argsToText(args: unknown): string {
  if (typeof args === 'string') return args;
  if (args !== null && args !== undefined && typeof args === 'object') {
    try {
      return JSON.stringify(args);
    } catch {
      return '';
    }
  }
  return '';
}

/**
 * 单条交互调用的生命周期证据（callId 键聚合；回放期间从 tool_call / tool_result /
 * approval_requested 三类行累积，收尾时把命中证据的 tool 卡转换为单一生命周期卡）。
 */
interface CallEvidence {
  tool: string;
  argsText: string;
  approvalSeen: boolean;
  pendingSeen: boolean;
  settled: boolean;
  decision: InteractionDecision | null;
  answer: string;
  resultSummary: string;
  resultIsError: boolean;
  question: string;
  command: string;
}

function emptyEvidence(): CallEvidence {
  return {
    tool: '',
    argsText: '',
    approvalSeen: false,
    pendingSeen: false,
    settled: false,
    decision: null,
    answer: '',
    resultSummary: '',
    resultIsError: false,
    question: '',
    command: '',
  };
}

/**
 * 证据 → 生命周期卡构造（回放收尾转换；实时侧 upsertInteractionItem/settle 同源
 * 共用 utils/interaction 的判定函数）。phase：终局 result 已见 → settled；仅挂起
 * result → held（等待表标注后升级 pending 交互态）。
 */
function interactionFromToolItem(
  item: Extract<UiItem, { kind: 'tool' }>,
  ev: CallEvidence,
): InteractionItem {
  const prompt = extractPrompt(item.tool, ev.argsText);
  return {
    kind: 'interaction',
    id: item.id,
    callId: item.callId,
    tool: item.tool,
    type: interactionTypeOf(item.tool),
    phase: ev.settled ? 'settled' : 'held',
    question: ev.question || prompt.question,
    command: ev.command || prompt.command,
    decision: ev.decision,
    answer: ev.answer,
    resultSummary: ev.resultSummary,
    resultIsError: ev.resultIsError,
    args: item.args ?? (ev.argsText || undefined),
    // 回放恢复卡建议兜底（后端联动批 1）：落库行无 suggestions 通道——exec 且
    // 命令可得时前端现算（后端 approve 复核兜安全边界）
    suggestions:
      interactionTypeOf(item.tool) === 'exec' && (ev.command || prompt.command)
        ? suggestRememberPrefixes(ev.command || prompt.command)
        : [],
  };
}

/**
 * 历史回放：终态 session_events → UI 项（增量游标语义见 GET events?cursor=）。
 *
 * 双形态行解析（utils/replayRows）：
 * - 业务行（翻译层落库）：text=工具名，meta {callId, args}/{callId, response, isError}
 * - codec 行（Runner 落库）：text=模型伴随正文（非工具名），工具名/参数在
 *   meta.parts 的 FunctionCall/FunctionResponse part——codec 行的伴随正文转
 *   assistant 气泡渲染，工具卡从 parts 取名（unknown 泛滥与思考文本装卡两大
 *   真机问题的收口点）。
 *
 * 配对与终态：tool_call 先以 unknown 占位，tool_result 按 callId 回填 ok/failed
 * （回放禁止出现 running spinner——孤儿 call（outcome_unknown/异常中断）落定
 * unknown 中性终态）；无配对 call 的 result 直接落终态项；同 callId 已结算的
 * 重复 result（双形态行并存 / resume 重放）跳过不落卡。
 * 历史行过滤：占位句（"Tool confirmation required ..."）与空 user 行（resume
 * 落库空行）跳过。
 * 交互生命周期聚合（三件套散落终结）：ask_user/审批调用按 callId 聚合证据
 * （挂起 result / 终局 result / approval 行），收尾统一转换为单一 InteractionItem
 * ——原"红失败卡 + 灰已处理条 + held 卡"散落由一张生命周期卡吸收。
 * 其余：思考落独立思考行（ReasoningItem，位于本步正文/工具行之前——连续
 * THINKING 行并成一块，时长按落库行时间差估算；user 行前的无宿主思考丢弃）；
 * codec tool_call 行的思考 part 与伴随正文随行落位（伴随正文先于工具行），紧随
 * 的业务 thinking / message 行同文本去重（真机 01a24dcf 行 3/4、10/11）；
 * compacted/ model_switched 渲染分隔条；run_started/finished/interrupted 收敛为轮次头
 * （对齐参照实现 Z3——一轮一头 + 时长/中断标注）；usage/checkpoint/steer
 * 不渲染。
 */
export function replayToItems(events: EventDto[]): UiItem[] {
  const items: UiItem[] = [];
  // callId → items 下标（result 回填寻址）
  const callIndex = new Map<string, number>();
  // 已结算 callId（双形态去重：同一次调用的 codec result 行 + 业务 result 行并存
  // ——先到者回填，后到者跳过；resume 重放的同 callId result 行同口径）
  const settledCalls = new Set<string>();
  // 交互生命周期证据（callId 键；收尾转换的输入）
  const evidence = new Map<string, CallEvidence>();
  const evidenceOf = (callId: string): CallEvidence => {
    let ev = evidence.get(callId);
    if (!ev) {
      ev = emptyEvidence();
      evidence.set(callId, ev);
    }
    return ev;
  };
  // 思考行缓冲（对齐参照实现 reasoning 行——思考是其正文/工具行之前的独立行）：
  // 连续到达的思考（中间无正文 / 工具 / 其他可见行）累积为一块，任何可见行落位前
  // 冲刷成一条 ReasoningItem。startAt = 首块前上一落库行时刻（思考自上一步结束
  // 起算），endAt = 末行落库时刻——时长估算的两端
  let pendingThinking: {
    text: string;
    id: string;
    startAt: string | null;
    endAt: string;
  } | null = null;
  // 最近一个思考块（缓冲中或已落行）的去重键集（各分片 + 整块）：业务 thinking
  // 行与之同文本即同一步的重复落库
  let lastThinkingKeys = new Set<string>();
  // codec 行已落伴随正文后，紧随的业务 message 行是同一步的重复落库（去重键）；
  // 其间出现任何非 message 事件即失效
  let dupMessage = '';
  // 上一落库行时刻（思考时长估算起点）
  let prevCreatedAt: string | null = null;
  /** 去重比较键：抹掉全部空白（codec 文本列是正文拼接、业务行分隔符可能不同）。 */
  const dedupeKey = (s: string) => s.replace(/\s+/g, '');
  const isDupThinking = (piece: string): boolean => {
    const key = dedupeKey(piece);
    return !!key && lastThinkingKeys.has(key);
  };
  const addThinking = (piece: string, ev: EventDto) => {
    if (pendingThinking) {
      pendingThinking = {
        ...pendingThinking,
        text: `${pendingThinking.text}\n${piece}`,
        endAt: ev.createdAt,
      };
      lastThinkingKeys.add(dedupeKey(piece));
      lastThinkingKeys.add(dedupeKey(pendingThinking.text));
    } else {
      pendingThinking = {
        text: piece,
        id: `o-${ev.ordinal}-think`,
        startAt: prevCreatedAt,
        endAt: ev.createdAt,
      };
      lastThinkingKeys = new Set([dedupeKey(piece)]);
    }
  };
  const flushThinking = () => {
    if (!pendingThinking) return;
    items.push({
      kind: 'reasoning',
      id: pendingThinking.id,
      text: pendingThinking.text,
      durationMs: estimateReasoningMs(pendingThinking.startAt, pendingThinking.endAt),
    });
    pendingThinking = null;
  };
  // 轮次头回放状态（对齐参照实现 Z3）：run 起止行收集——头插在 run_started 落位处，
  // 终态行落时长/中断标注；挂起收尾（held reason）不终结轮次头（resume 的
  // run_started 复用——一轮一头）。无 run 行的旧会话不插头（零破坏）
  let runStartAt: string | null = null;
  let openTurnHeadIdx: number | null = null;
  const diffMs = (from: string | null, to: string): number => {
    if (!from) return 0;
    const ms = Date.parse(to) - Date.parse(from);
    return Number.isFinite(ms) ? Math.max(0, ms) : 0;
  };
  /** 关闭未终结轮次头（终态行/错误行落位时）。 */
  const closeTurnHead = (state: 'done' | 'interrupted', at: string | null, until: string) => {
    if (openTurnHeadIdx === null) return;
    const head = items[openTurnHeadIdx];
    if (head?.kind === 'turn_head') {
      items[openTurnHeadIdx] =
        state === 'done' ? { ...head, state, durationMs: diffMs(at, until) } : { ...head, state };
    }
    openTurnHeadIdx = null;
    runStartAt = null;
  };

  const pushToolCall = (callId: string, rawName: string, argsText: string) => {
    const ev = evidenceOf(callId);
    if (rawName) ev.tool = rawName;
    if (argsText) ev.argsText = argsText;
    // 双形态 call 行去重（同 callId 的 codec 行与业务行并存——真机 01a250b8 证据）：
    // 只落先到的一张卡，后到行仅补证据（与 result 侧 settledCalls 去重对称——
    // 原实现 call 行漏去重会双卡：先到卡 unknown 滞留 + 后到卡回填）
    if (callIndex.has(callId) || settledCalls.has(callId)) return;
    // 思考行在其后的工具行之前落位（参照行序：reasoning → toolCall）——必须先于
    // callIndex 登记，否则登记的下标落到思考行上（result 回填寻址错位出双卡）
    flushThinking();
    callIndex.set(callId, items.length);
    items.push({
      kind: 'tool',
      id: `t-${items.length}-${callId}`,
      callId,
      tool: deriveToolLabel(rawName, argsText),
      status: 'unknown', // 占位：待 result 回填；无配对则保持（回放无 running）
      summary: '',
      args: argsText || undefined,
    });
  };

  const applyResult = (
    callId: string,
    rawName: string,
    argsText: string,
    isError: boolean,
    response: unknown,
    summary: string,
  ) => {
    // 生命周期证据先累积（挂在 settledCalls 去重之前——重复挂起 result/双形态行
    // 同口径，已终局的决定不被后续行覆盖）
    const ev = evidenceOf(callId);
    if (rawName && !ev.tool) ev.tool = rawName;
    if (argsText && !ev.argsText) ev.argsText = argsText;
    const d = decisionOfResponse(rawName, response);
    if (d.pending) {
      ev.pendingSeen = true;
    } else if (!ev.settled) {
      ev.settled = true;
      ev.decision = d.decision;
      ev.answer = d.answer;
      ev.resultSummary = d.resultSummary;
      ev.resultIsError = d.resultIsError;
    }
    // 双形态/result 重放去重：同 callId 已结算直接跳过（不产生第二张卡）
    if (settledCalls.has(callId)) return;
    const idx = callIndex.get(callId);
    settledCalls.add(callId);
    // 确认挂起中间态（response status=confirmation_pending，adk-core 同口径）：
    // 等待用户决定语义而非工具失败——统一落 held 中性态（"等待用户回答"）。
    // 覆盖两类旧行据：业务行 C2 修复前 isError=true 落库、codec 行无 isError
    // 字段仅 error 键误判——原实现均渲染红色失败卡（用户实测死锁链一环）。
    // 该态的证据已在上方聚合，收尾统一转换为交互生命周期卡。
    // 中断未知响应（response.status=outcome_unknown，adk-runner
    // answer_interrupted 口径）：被打断 run 的 in-flight 回执落库行——回放侧同
    // 口径落 aborted 中性终态（审计 P2：不打 ✓ 成功暗示）
    const status = d.pending
      ? ('held' as const)
      : isOutcomeUnknownResponse(response)
        ? ('aborted' as const)
        : isError
          ? ('failed' as const)
          : ('ok' as const);
    if (idx !== undefined) {
      callIndex.delete(callId);
      const it = items[idx];
      if (it && it.kind === 'tool') {
        // call 行无名（codec 行缺 FunctionCall part）时用 result 侧工具名修正
        items[idx] = {
          ...it,
          tool: it.tool === 'unknown' && rawName ? deriveToolLabel(rawName, argsText) : it.tool,
          status,
          summary,
          response,
        };
        return;
      }
    }
    // 孤儿 result（call 行未落库）：直接落终态项
    flushThinking();
    items.push({
      kind: 'tool',
      id: `t-${items.length}-${callId}`,
      callId,
      tool: deriveToolLabel(rawName, argsText),
      status,
      summary,
      args: argsText || undefined,
      response,
    });
  };

  /** codec 行切片落位（一步模型响应的完整切片，按 parts 顺序）：思考 part 入
   *  缓冲、正文 part 落助手行、函数调用落工具卡——行序对齐参照实现（reasoning →
   *  assistantText → toolCall，与实时流同序）。text 列兜底：parts 无正文 part 但
   *  text 列有伴随正文（落库形态——Text part 拼接进 text 列）→ 视作首个调用之前
   *  的一个正文 part。 */
  const emitCodecParts = (ev: EventDto, meta: unknown) => {
    const parts = codecPartsOf(meta);
    const columnText = (ev.text ?? '').trim();
    if (columnText && !parts.some((p) => p.type === 'text')) {
      const firstCall = parts.findIndex((p) => p.type === 'call');
      parts.splice(firstCall === -1 ? parts.length : firstCall, 0, {
        type: 'text',
        text: columnText,
      });
    }
    let emittedText = '';
    parts.forEach((part, i) => {
      switch (part.type) {
        case 'thinking':
          addThinking(part.text, ev);
          break;
        case 'text': {
          // 思考行先于其正文落位
          flushThinking();
          const text = stripGoalProtocolPrefix(part.text);
          // 剥前缀 / 占位后无正文不落行（纯前缀行 / 纯判定行）
          if (!text || isPlaceholderConfirmation(text)) break;
          items.push({
            kind: 'message',
            id: `n-${ev.ordinal}-${i}`,
            role: 'assistant',
            text,
            // 落库行时刻（实时行 text_start 同样带 timestamp——两路同形）：轮次
            // 操作条时刻 + 隐式轮次头时长（通知续跑轮 = 通知行 → 末条回复）
            timestamp: ev.createdAt,
          });
          emittedText += part.text;
          break;
        }
        case 'call':
          pushToolCall(part.callId, part.name, part.argsText);
          break;
        case 'result':
          // item 282 C-1：显示用 uiResponse（带内联图时含 base64/mimeType——与
          // 实时 SSE 同形，ToolCard 直出 data URL）；错误判定/摘要用原始 response
          // （base64 不进摘要文本）
          applyResult(
            part.callId,
            part.name,
            '',
            isErrorResponse(part.response),
            part.uiResponse ?? part.response,
            deriveResultSummary(part.response),
          );
          break;
      }
    });
    if (emittedText) dupMessage = dedupeKey(emittedText);
  };

  for (const ev of events) {
    const meta = ev.meta ?? null;
    // 伴随正文去重键只在「codec 行 → 紧随的 message 行」之间有效
    if (ev.kind !== 'message') dupMessage = '';
    switch (ev.kind) {
      case 'message': {
        if (ev.role === 1) {
          // 无人值守机制行剥离（追加批 B 续跑指令 + R2-I1 校验轮指令）：goal
          // worker 内部机制 user turn → 续跑轮取目标文本单行呈现、校验轮整行
          // 剥离；无可呈现内容（含空行）不渲染不冲刷挂起面。
          // item 272 G3 渲染面防御：`[附件 file …]` 标记行剥离（Backend 同批
          // 在锚层剥离主改；此处只兜旧会话回放/联调窗口——锚层未剥时渲染面
          // 不重复渲染机器标记行，纯标记行剥空后按"无可呈现内容"走附件行守卫）
          const userText = stripAttachmentNoteLines(stripUnattendedDirective(ev.text ?? ''));
          // 期B B2 回放轻引用 → item 272 G2 泛化：codec 行 meta.parts 的
          // annotations.fileId 锚 → 附件元数据（image 与非图同收，kind 自 mime
          // 推；气泡附件区经 fileId 走 /api/files/{id}——图片惰性重建缩略图、
          // 非图下载胶囊。存量行无锚为空数组——登记限制仅新行生效）
          const attRefs = isCodecRowMeta(meta) ? userAttachmentRefsOf(meta) : [];
          // 展示名按类分计数（锚面无原文件名——下载名在取字节时由
          // Content-Disposition 解析，见 MessageBubble ReplayFileAttachment）
          let imageSeq = 0;
          let fileSeq = 0;
          const replayAttachments: MessageAttachment[] = attRefs.map((r) => ({
            id: r.fileId,
            name: r.kind === 1 ? `图片 ${++imageSeq}` : `文件 ${++fileSeq}`,
            mime: r.mime,
            size: r.size,
            kind: r.kind,
            fileId: r.fileId,
          }));
          if (!userText.trim() && replayAttachments.length === 0) break;
          // user 气泡前的挂起 thinking 无宿主（thinking 恒属于其后 assistant）——丢弃
          pendingThinking = null;
          items.push({
            kind: 'message',
            id: `o-${ev.ordinal}`,
            role: 'user',
            text: userText,
            // 落库行 createdAt 原值（审计 P3 #22）：轮次导航 title 时间段数据源
            timestamp: ev.createdAt,
            ...(replayAttachments.length > 0 ? { attachments: replayAttachments } : {}),
          });
        } else if (ev.role === 2 && isCodecRowMeta(meta)) {
          // codec 形态的 assistant 行：parts 切片落位（同 tool_call codec 分支）
          emitCodecParts(ev, meta);
        } else if (ev.role === 2) {
          // GOAL 协议前缀剥离（评审 I-4 GOAL_COMPLETE + R2-I1 GOAL_VERDICT
          // 回放通道）：goal 宣告轮/校验轮 assistant 落库行剥前缀显一句话
          // 摘要/理由（与流式 text_delta 同函数同口径）；剥后空（纯前缀行/
          // 纯判定行）与占位句一律不渲染
          const raw = (ev.text ?? '').trim();
          const text = stripGoalProtocolPrefix(raw);
          // 占位句历史行过滤（"Tool confirmation required for ..."——后端抑制只管新增）
          if (isPlaceholderConfirmation(text)) break;
          // 同一步正文已随 codec 行先落（emitCodecParts）→ 业务 message 行是重复
          // 落库，同文本去重（真机 01a24dcf 行 3/4、10/11）
          if (dupMessage) {
            const dup = dedupeKey(raw) === dupMessage;
            dupMessage = '';
            if (dup) break;
          }
          // 空气泡守卫：剥前缀/占位后无正文不渲染（思考是独立行，不挂气泡）
          if (!text) break;
          // 思考行先于其正文落位
          flushThinking();
          items.push({
            kind: 'message',
            id: `o-${ev.ordinal}`,
            role: 'assistant',
            text,
            timestamp: ev.createdAt,
          });
        }
        break;
      }
      case 'tool_call': {
        if (businessCallIdOf(meta) !== null) {
          // 业务行（role4，meta {callId, args}）：text=工具名——挂起思考先落行
          flushThinking();
          const m = (meta ?? {}) as Record<string, unknown>;
          const argsText = argsToText(m['args']);
          pushToolCall(businessCallIdOf(meta)!, ev.text ?? '', argsText);
        } else if (isCodecRowMeta(meta)) {
          // codec 行（role2，meta.actions 存在）：一步模型响应的完整切片，parts /
          // text 列按模型输出顺序落行（emitCodecParts）
          emitCodecParts(ev, meta);
        }
        break;
      }
      case 'tool_result': {
        if (businessCallIdOf(meta) !== null) {
          const m = (meta ?? {}) as Record<string, unknown>;
          const isError = m['isError'] === true;
          const argsText = argsToText(m['args']);
          const response = m['response'];
          applyResult(
            businessCallIdOf(meta)!,
            ev.text ?? '',
            argsText,
            isError,
            response,
            deriveResultSummary(response),
          );
        } else if (isCodecRowMeta(meta)) {
          // codec tool_result 行（role2，text 空）：不渲染叙述/卡，parts 仅用于配对回填
          for (const res of codecResultsOf(meta)) {
            applyResult(
              res.callId,
              res.name,
              '',
              isErrorResponse(res.response),
              // 显示用 uiResponse（C-1：inline_data 截图回放 → data URL）；摘要/错误用原始 response
              res.uiResponse ?? res.response,
              deriveResultSummary(res.response),
            );
          }
        }
        break;
      }
      case 'thinking': {
        // THINKING 行：codec 形态（meta.actions 存在，正文在 parts）走切片落位；
        // 业务形态（正文在 text 列）入思考缓冲——同一步的 codec 行已带同文本
        // （tool_call 行的思考 part / 紧前的 codec thinking 行）→ 业务行是重复
        // 落库，跳过
        if (isCodecRowMeta(meta)) {
          emitCodecParts(ev, meta);
          break;
        }
        const piece = (ev.text ?? '').trim();
        if (!piece || isDupThinking(piece)) break;
        addThinking(piece, ev);
        break;
      }
      case 'compacted':
        flushThinking();
        items.push({ kind: 'divider', id: `o-${ev.ordinal}`, variant: 'compacted' });
        break;
      case 'model_switched': {
        flushThinking();
        const sw = modelSwitchOf(meta, ev.text);
        items.push({
          kind: 'divider',
          id: `o-${ev.ordinal}`,
          variant: 'model_switched',
          ...(sw ?? {}),
        });
        break;
      }
      case 'approval_requested': {
        // 占位句过滤（codec role2 行 "Tool confirmation required for ..."——真机
        // 行 17/26；后端抑制只管新增，回放兼容存量）；业务行（role4，meta 无 actions）
        // 才是已结算审批行。ask 入参双键提取问题文本（questions JSON 串数组取首项
        // / question 直挂——真机行 13/19 两形态并存）。
        const m = (meta ?? {}) as Record<string, unknown>;
        if (isPlaceholderConfirmation(ev.text) || isCodecRowMeta(meta)) break;
        flushThinking();
        const argsObj =
          m['args'] && typeof m['args'] === 'object' && !Array.isArray(m['args'])
            ? (m['args'] as Record<string, unknown>)
            : null;
        // 审批行证据聚合（不再落独立灰条）：callId（落库行 meta.functionCallId——
        // 与 SSE 事件/等待表同键）命中既有 tool 卡则只记证据（收尾统一转换为
        // 单一生命周期卡）；无任何卡的工具行缺失场景 → 就地落 unknown 相位卡
        // （灰色"审批已处理"语义，等待表标注后升级 pending 交互态）
        const callId = m['functionCallId'];
        if (typeof callId !== 'string' || !callId) break;
        const ce = evidenceOf(callId);
        ce.approvalSeen = true;
        if (!ce.tool) ce.tool = ev.text ?? '';
        const argsText = argsObj ? argsToText(argsObj) : '';
        if (argsText && !ce.argsText) ce.argsText = argsText;
        const prompt = extractPrompt(ev.text || '', argsText);
        if (prompt.question && !ce.question) ce.question = prompt.question;
        if (prompt.command && !ce.command) ce.command = prompt.command;
        const hasItem = items.some(
          (it) => (it.kind === 'tool' || it.kind === 'interaction') && it.callId === callId,
        );
        if (!hasItem) {
          items.push({
            kind: 'interaction',
            id: `o-${ev.ordinal}`,
            callId,
            tool: deriveToolLabel(ev.text ?? '', argsText),
            type: interactionTypeOf(ev.text ?? ''),
            // 证据已含终局（approval_resolved 超时行先行——后端联动批 6）落
            // settled denied；否则 unknown 灰态（等待表标注后升级 pending 交互态）
            phase: ce.settled ? 'settled' : 'unknown',
            question: ce.question,
            command: ce.command,
            decision: ce.settled ? ce.decision : null,
            answer: '',
            resultSummary: ce.resultSummary,
            resultIsError: ce.resultIsError,
            args: argsText || undefined,
            // 回放无 suggestions 通道（落库行 meta 不带）——exec 且命令可得时
            // 前端现算兜底（后端 approve 复核兜安全，offered-only 边界不前移）
            suggestions:
              interactionTypeOf(ev.text ?? '') === 'exec' && ce.command
                ? suggestRememberPrefixes(ce.command)
                : [],
          });
        }
        break;
      }
      case 'approval_resolved': {
        // 终态落库行（用户回填成功即落；"timeout" 为旧 TTL 语义存量行）：审批
        // 证据 + outcome 决定标记（approved/denied/answered——tool_result 终局行
        // 随后的同向判定收敛，先到为准不翻转）。已落卡就地更新（行序晚于
        // approval_requested——恢复卡已以 unknown 落位）
        const m = (meta ?? {}) as Record<string, unknown>;
        if (isPlaceholderConfirmation(ev.text) || isCodecRowMeta(meta)) break;
        const callId = typeof m['functionCallId'] === 'string' ? m['functionCallId'] : '';
        if (!callId) break;
        const ce = evidenceOf(callId);
        ce.approvalSeen = true;
        if (!ce.tool) ce.tool = typeof m['tool'] === 'string' ? m['tool'] : '';
        if (!ce.settled) {
          const outcome = typeof m['outcome'] === 'string' ? m['outcome'] : 'timeout';
          const s = settledOfOutcome(outcome, ce.tool, ev.text ?? '');
          ce.settled = true;
          ce.decision = s.decision;
          ce.answer = s.answer || ce.answer;
          ce.resultSummary = s.resultSummary;
          ce.resultIsError = s.resultIsError;
          // 已落 interaction 卡就地落终态（unknown/held → settled）
          const idx = items.findIndex((it) => it.kind === 'interaction' && it.callId === callId);
          if (idx !== -1) {
            const target = items[idx];
            if (target?.kind === 'interaction') {
              items[idx] = {
                ...target,
                phase: 'settled',
                decision: s.decision,
                answer: s.answer || target.answer,
                resultSummary: s.resultSummary,
                resultIsError: s.resultIsError,
              };
            }
          }
        }
        break;
      }
      case 'artifact': {
        // 产物落库行回放（后端联动批 4：kind=artifact——实时/回放同源产物卡）
        const m = (meta ?? {}) as Record<string, unknown>;
        flushThinking();
        const relPath = typeof m['path'] === 'string' ? (m['path'] as string) : '';
        const name = relPath.split('/').filter(Boolean).pop() || undefined;
        items.push({
          kind: 'artifact',
          id: `o-${ev.ordinal}`,
          // 回放行的存储坐标缺席（meta 只带工作区相对 path）——objectKey 空、
          // filename 由 path 末段派生（卡片渲染 filename 优先）
          objectKey: '',
          digest: typeof m['digest'] === 'string' ? (m['digest'] as string) : '',
          filename: name,
          mime: typeof m['mime'] === 'string' ? (m['mime'] as string) : undefined,
          size: typeof m['size'] === 'number' ? m['size'] : undefined,
          fileId: typeof m['fileId'] === 'string' ? (m['fileId'] as string) : undefined,
          // origin（item 331 分流锚）：存量行 meta 无 origin → undefined → 兜底
          // 全量呈现（D-329-5 现行为）
          origin: typeof m['origin'] === 'number' ? m['origin'] : undefined,
        });
        break;
      }
      case 'run_started': {
        // 轮次头（对齐参照实现 Z3）：run 开轮插头（用户消息行之后——落库时序）；
        // 已开着（挂起续跑的 resume run）复用不重插，但刷新时长起点（挂起等待段
        // 不计入已工作时长）
        runStartAt = ev.createdAt;
        if (openTurnHeadIdx !== null) break;
        // 挂起思考属于上一轮：随 flushNarration 先落行，再开新头
        flushThinking();
        items.push({ kind: 'turn_head', id: `o-${ev.ordinal}-th`, state: 'running' });
        openTurnHeadIdx = items.length - 1;
        break;
      }
      case 'run_finished':
        // 轮次头落 done + 已工作时长（本段 run 起止行时间差——挂起等待不计）；
        // 挂起思考先落行（留在本轮内）
        flushThinking();
        closeTurnHead('done', runStartAt, ev.createdAt);
        break;
      case 'run_interrupted':
        // 真实中断落 interrupted（已停止）；挂起收尾（held reason，wire 同源）
        // 不终结——resume 的 run_started 复用同头
        if ((ev.text ?? '') === RUN_HELD_REASON) break;
        flushThinking();
        closeTurnHead('interrupted', null, ev.createdAt);
        break;
      case 'run_error':
        // 落库形态（translate.rs row_lifecycle）：meta 仅 {runId}，真实错误 message 在 text 列
        flushThinking();
        closeTurnHead('interrupted', null, ev.createdAt);
        items.push({
          kind: 'run_error',
          id: `o-${ev.ordinal}`,
          // 现状对齐：ErrorEnvelope 必填 detail（JsonValue | null）
          envelope: {
            code: 9001,
            message: ev.text ?? '未知错误',
            detail: null,
            traceId: '',
          },
        });
        break;
      default:
        // usage/checkpoint/steer 不渲染（状态条/附件链接承担）
        break;
    }
    prevCreatedAt = ev.createdAt;
  }
  // 收尾：仍挂起的思考落行
  flushThinking();
  // 交互生命周期转换（三件套散落终结）：命中证据（审批行/挂起 result）的 tool 卡
  // 原位转换为单一生命周期卡——位置停在调用发起行，审批行/回执不再另落条目
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (!it || it.kind !== 'tool') continue;
    const ce = evidence.get(it.callId);
    if (!ce || (!ce.approvalSeen && !ce.pendingSeen)) continue;
    items[i] = interactionFromToolItem(it, ce);
  }
  return items;
}

export type ChatAction =
  | { type: 'apply'; event: SseEvent }
  // reset 承担回放装载成功终态（loaded=true；loadFailed 清零）
  | { type: 'reset'; items: UiItem[] }
  | { type: 'usage_restore'; used: number; window: number }
  // attachments（可选）：已上传附件元数据随 optimistic 气泡落位（当轮实时显示；
  // 空数组归一 undefined 保持无附件项形态与历史一致）
  | { type: 'optimistic_user'; text: string; attachments?: MessageAttachment[]; id?: string }
  // 按 id 移除消息项（队列派发早退失败回收 optimistic 用户气泡——不留孤儿行）
  | { type: 'remove_items'; ids: string[] }
  // 决定消账（approve/ask 回填成功路径）：带 callId 只清「本决定」的挂起态——
  // 恢复轮重派期间兄弟调用可能已重新挂起（新 approval_requested 落
  // pendingApproval），无条件清空会把新挂起卡的实时 pending 态误杀
  | { type: 'approval_done'; callId?: string }
  // 交互生命周期卡乐观落定（决定/回答提交时立即回显——"决定落卡面"）：
  // exec 决策点击即落（与原 decided 禁用态 parity）；ask 回答提交成功后落（失败
  // 回退可编辑态重试）。终局 tool_call_finished 随后以真实结果覆写（结果摘要/失败）。
  // origin（恢复链合成卡的持久化证据）：等待表条目无消息流证据时恢复卡是 restored
  // 投影（removeRestored 即消失）——落定态经 origin 落入 items 持久承载（回显不丢）
  | {
      type: 'interaction_settled';
      callId: string;
      decision: InteractionDecision;
      answer?: string;
      origin?: { tool: string; preview: string };
    }
  // 回放装载失败终态（loaded=true + loadFailed=true）：MessageList 渲染错误横幅
  //（请求期骨架屏由 loaded=false 承载）
  | { type: 'replay_failed' }
  // 会话切换过渡（P1 审计 #4）：sessionId 变化/重装载时回放请求在途，state 若
  // 残留上一会话的 items 且 loaded=true，切换瞬间旧会话内容既可见又可操作，
  // 直到回包才被 reset 顶掉（闪旧）。切换即归零（空 items + loaded=false 回骨
  // 架屏），对齐参照实现"装载中骨架屏全遮罩"的过渡形态
  | { type: 'session_switching' }
  // steer 内联提示消账（组件侧 3 秒计时到期触发）
  | { type: 'steer_note_dismiss' }
  // 本地打断兜底（审计 P2，对齐参照 cancelRun）：cancel() abort SSE 后，后端补发
  // 的 outcome_unknown 回执与 run_interrupted 因流断开丢失——in-flight 工具卡保持
  // running 假活动直到刷新。本地立即落 aborted 终态（与回放 outcome_unknown 判定
  // 同口径；后续 run_interrupted 经恢复流到达时卡已终态，幂等不受影响）
  | { type: 'cancel_local' }
  // goal 快照回读装载（useGoalSnapshot：GET 一次；null = 会话未设置目标）
  | { type: 'goal_loaded'; goal: GoalSnapshot | null }
  // board 通知条关闭（用户点 × 主动消账——通知信号不持久化，重进会话即消失）
  | { type: 'board_notice_dismiss' }
  // 子代理列表回读装载（useSubagentSnapshots：GET 一次；空数组 = 会话无子代理，
  // 同时承担重进会话时清空旧 map 的语义——goal_loaded 先例同款）
  | { type: 'subagents_loaded'; subagents: SubagentSnapshot[] }
  // 子代理快照单条 upsert（形态重构批：POST /subagents/{id}/cancel 落账回包
  // 写回——空闲会话页无 SSE 通道时的唯一即时刷新路径，与 SSE 推送同值幂等）
  | { type: 'subagent_upsert'; subagent: SubagentSnapshot }
  // B3 活跃期游标续拉合并（hooks.useSessionEventTail）：续拉增量行经
  // replayToItems 重放后的项按 id 合并进主流——id 命中原位替换（同一行内容
  // 演进：tool 占位卡→回执终态 / 思考块补尾），tool/interaction 按 callId 命中
  // 原位替换（回放工具卡 id 含段内下标——尾部缓冲增长重放会移位，callId 是
  // 稳定业务键），其余追加（notice 轮新行——时序即到达序）。turn_head id 命中
  // 跳过不替换（重放头恒 done——实时侧状态机已承载 running/中断收尾，替换会
  // 回写实时状态）；usage/goal/running 等其余状态零触碰
  | { type: 'items_merge'; items: UiItem[] }
  | { type: 'noop' };

export function chatReducer(state: ChatState, action: ChatAction): ChatState {
  switch (action.type) {
    case 'apply':
      return applySseEvent(state, action.event);
    case 'reset':
      // 装载成功终态：initialChatState 重建 + loaded 置位（骨架屏收敛）。
      // goal/subagents 保留现值——回放装载时序回归修正（真机实证）：GET goal/
      // subagents 快照回包快于 events 全量回放（单行 vs 全量），goal_loaded/
      // subagents_loaded 先落、reset 后到会把它冲回 null，而各自 hook 的 effect
      // 不因 reset 重跑（deps 不含装载时机），卡面从此空缺（goal/子代理卡真机
      // 不渲染的根因）。归零语义由 session_switching 承担（切换即清，回包后
      // loaded action 注入的是新会话快照——保留现值不会残留上一会话数据）
      return {
        ...initialChatState,
        loaded: true,
        items: action.items,
        goal: state.goal,
        subagents: state.subagents,
      };
    case 'usage_restore':
      // 回放恢复用量（审计 P2"重进会话用量不恢复"根修）：最后一条 USAGE 行的
      // meta.total/window → state.usage（圆环/面板回放可见；行缺席不动=旧会话
      // 无计量数据时保持 null 圆环隐藏）。window<=0 兜底（种子行损坏/旧后端零值
      // ——除零防护与 UsageBar percent 同口径）：不恢复，保持现值（null 或既有
      // 实时计量——损坏种子不顶掉好数据）
      if (action.window <= 0) return state;
      return { ...state, usage: { used: action.used, window: action.window, breakdown: [] } };
    case 'optimistic_user':
      return {
        ...state,
        items: state.items.concat({
          kind: 'message',
          id: action.id ?? nextId('m'),
          role: 'user',
          text: action.text,
          attachments: action.attachments?.length ? action.attachments : undefined,
          // 发送时刻（审计 P3 #22）：轮次导航 title 时间段数据源
          timestamp: new Date().toISOString(),
        }),
      };
    case 'remove_items': {
      const drop = new Set(action.ids);
      return { ...state, items: state.items.filter((it) => !drop.has(it.id)) };
    }
    case 'approval_done':
      // 消账只清「本决定」的挂起态：callId 缺省（旧调用形态）或命中当前挂起
      // → 清；不同 callId（兄弟调用恢复轮重新挂起的更新值）→ 保留现值防误杀
      return {
        ...state,
        pendingApproval:
          !action.callId || state.pendingApproval?.callId === action.callId
            ? null
            : state.pendingApproval,
      };
    case 'interaction_settled': {
      const exists = state.items.some(
        (it) => it.kind === 'interaction' && it.callId === action.callId,
      );
      if (!exists && action.origin) {
        // 恢复链合成卡持久化：等待表投影随 removeRestored 消失——落定卡以 origin
        // 证据落入 items（问题/命令保留，终局结果摘要由 resume finished 覆写）
        const prompt = extractPrompt(action.origin.tool, action.origin.preview);
        return {
          ...state,
          items: state.items.concat({
            kind: 'interaction',
            id: nextId('ix'),
            callId: action.callId,
            tool: action.origin.tool,
            type: interactionTypeOf(action.origin.tool),
            phase: 'settled',
            question: prompt.question,
            command: prompt.command,
            decision: action.decision,
            answer: action.answer ?? '',
            resultSummary: '',
            resultIsError: false,
            args: action.origin.preview,
          }),
        };
      }
      return {
        ...state,
        items: state.items.map((it) =>
          it.kind === 'interaction' && it.callId === action.callId
            ? {
                ...it,
                phase: 'settled',
                decision: action.decision,
                answer: action.answer ?? it.answer,
              }
            : it,
        ),
      };
    }
    case 'replay_failed':
      return { ...state, loaded: true, loadFailed: true };
    case 'session_switching':
      // 切换即归零（P1 审计 #4）：goal/subagents 由各自 loaded action 重新注入，
      // usage/steer 等内存态随 initialChatState 一并清空——骨架屏遮罩到回包
      return { ...initialChatState };
    case 'steer_note_dismiss':
      return { ...state, steerNote: null };
    case 'goal_loaded':
      return { ...state, goal: action.goal };
    case 'board_notice_dismiss':
      return { ...state, boardNotice: null };
    case 'subagents_loaded': {
      // 列表转 map（id 键）整体替换：GET 回读是事实源投影，覆盖 SSE 可能残留
      // 的过期条目（重进会话 / 会话切换兜底）
      const subagents: Record<string, SubagentSnapshot> = {};
      for (const snap of action.subagents) {
        subagents[snap.id] = snap;
      }
      return { ...state, subagents };
    }
    case 'subagent_upsert':
      // 单条 upsert（取消回包写回——与服务端事实快照同值幂等）
      return upsertSubagent(state, action.subagent);
    case 'items_merge': {
      // B3 续拉合并（id 寻址；语义见 ChatAction items_merge 注释）：
      // 建既有 id→下标与 callId→下标两张索引一次过，替换/追加 O(n)
      const byId = new Map<string, number>();
      const byCallId = new Map<string, number>();
      state.items.forEach((it, i) => {
        byId.set(it.id, i);
        if (it.kind === 'tool' || it.kind === 'interaction') byCallId.set(it.callId, i);
      });
      const out = state.items.slice();
      let touched = false;
      for (const it of action.items) {
        if (it.kind === 'turn_head' && byId.has(it.id)) continue;
        const idIdx = byId.get(it.id);
        if (idIdx !== undefined) {
          if (out[idIdx] === it) continue; // 同引用幂等（基线重放全同值时零触碰）
          out[idIdx] = it;
          touched = true;
          continue;
        }
        const callIdx =
          it.kind === 'tool' || it.kind === 'interaction' ? byCallId.get(it.callId) : undefined;
        if (callIdx !== undefined) {
          if (out[callIdx] === it) continue;
          out[callIdx] = it;
          byId.set(it.id, callIdx);
          touched = true;
          continue;
        }
        byId.set(it.id, out.length);
        if (it.kind === 'tool' || it.kind === 'interaction') {
          byCallId.set(it.callId, out.length);
        }
        out.push(it);
        touched = true;
      }
      return touched ? { ...state, items: out } : state;
    }
    case 'cancel_local': {
      // 本地打断兜底：in-flight 工具卡立即落 aborted（真实中断语义——用户主动
      // 打断非审批挂起），轮次头同步落 interrupted（run_interrupted SSE 可能
      // 因流断开丢失——头不再悬挂 running 假活动），其余收尾与真实中断分支同口径
      const openIdx = lastOpenTurnHeadIdx(state.items);
      const items =
        openIdx !== -1
          ? state.items.map((it, i) =>
              i === openIdx && it.kind === 'turn_head'
                ? { ...it, state: 'interrupted' as const }
                : it,
            )
          : state.items;
      return {
        ...state,
        running: false,
        activeRunId: null,
        items: endStreaming(items, { markAborted: true }),
        pendingApproval: null,
      };
    }
    case 'noop':
      return state;
  }
}

const chatStateContext = createContext<ChatState>(initialChatState);
const chatDispatchContext = createContext<Dispatch<ChatAction> | null>(null);

export function ChatProvider(props: { children: ReactNode }) {
  const [state, dispatch] = useReducer(chatReducer, initialChatState);
  const { Provider } = chatStateContext;
  const { Provider: DispatchProvider } = chatDispatchContext;
  return (
    <DispatchProvider value={dispatch}>
      <Provider value={state}>{props.children}</Provider>
    </DispatchProvider>
  );
}

export function useChatState(): ChatState {
  return useContext(chatStateContext);
}

export function useChatDispatch(): Dispatch<ChatAction> {
  const dispatch = useContext(chatDispatchContext);
  if (!dispatch) throw new Error('ChatDispatch 未注入：缺少 ChatProvider');
  return dispatch;
}
