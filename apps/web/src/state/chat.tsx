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
import {
  businessCallIdOf,
  codecCallsOf,
  codecResultsOf,
  codecThinkingOf,
  deriveResultSummary,
  deriveToolLabel,
  extractAskQuestion,
  isCodecRowMeta,
  isConfirmationPendingResponse,
  isErrorResponse,
  isPlaceholderConfirmation,
  modelSwitchOf,
} from '@/utils/replayRows';

/**
 * 用户消息附件元数据（当轮实时链路）：run 请求携带 UploadAck.id，气泡附件区按
 * kind/mime 分流缩略图或文件胶囊。回放不含此元数据（登记限制）：附件落库仅以
 * codec 行 meta.parts 的 InlineData 重载荷形态存在（无 id/filename 轻量引用），
 * 附件显示仅当轮有效，刷新回放后只剩正文。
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
  /** 图片本地预览 objectURL（composer 选文件时直读 File 生成，仅当轮有效；
   * 不指向 /api/files/{id}——该端点需 Bearer 头，img src 无法携带） */
  url?: string;
}

export interface MessageItem {
  kind: 'message';
  id: string;
  role: 'user' | 'assistant';
  text: string;
  thinking?: string;
  streaming?: boolean;
  /** 用户消息附件（仅当轮实时显示；回放路径不携带，见 MessageAttachment 注释） */
  attachments?: MessageAttachment[];
}

export interface ToolCallItem {
  kind: 'tool';
  id: string;
  callId: string;
  tool: string;
  // running：仅流式在途；ok/failed：终态；unknown：回放孤儿（call 行无配对
  // result——模型 outcome_unknown/异常中断），恒已结束，禁出现转圈 spinner；
  // held：确认挂起中间态（response status=confirmation_pending——审批回路等待
  // 用户决定，非工具失败；回放侧渲染中性"等待用户回答"，与 C2 流式豁免同源）
  status: 'running' | 'ok' | 'failed' | 'unknown' | 'held';
  summary: string;
  // 工具参数 JSON 文本（回放填充；SSE started 无参数不填）——卡片据此派生
  // 语义标题（shell 命令 / 文件路径）
  args?: string;
}

/** 分隔条项（compacted / model_switched——回放补全，流式 compacted 同形态）。 */
export interface DividerItem {
  kind: 'divider';
  id: string;
  variant: 'compacted' | 'model_switched';
  from?: string;
  to?: string;
}

/** 审批回放静态行：approval_requested 已结算落库形态（非交互，显示已处理语义）。
 * callId（落库行 meta.functionCallId——与 SSE 事件/等待表同键）：该等待项仍在
 * 等待表（刷新态恢复链）时灰条隐藏、由底部恢复交互卡承载，防同 callId 双渲染。 */
export interface ApprovalReplayItem {
  kind: 'approval_replay';
  id: string;
  callId?: string;
  tool: string;
  preview: string;
}

export interface ErrorItem {
  kind: 'run_error';
  id: string;
  envelope: ErrorEnvelope;
}

export type UiItem =
  | MessageItem
  | ToolCallItem
  | DividerItem
  | ApprovalReplayItem
  | ErrorItem;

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
  // 转 number 后入 UI 状态，UsageBar 直接消费
  usage: { used: number; window: number } | null;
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

function endStreaming(items: UiItem[]): UiItem[] {
  return items.map((it) => {
    if (it.kind === 'message' && it.streaming) {
      return { ...it, streaming: false };
    }
    // 停靠/中断落定（真机"同时转圈"根因）：run 收尾时 in-flight 工具卡不得保持
    // running 渐变（与审批条/思考旁注并存呈假活动）——落 held 中性态；恢复轮
    // RESUME HELD CALLS 重派时经 tool_call_started 按 callId upsert 重激活
    if (it.kind === 'tool' && it.status === 'running') {
      return { ...it, status: 'held' as const };
    }
    return it;
  });
}

export function applySseEvent(state: ChatState, event: SseEvent): ChatState {
  switch (event.type) {
    case 'run_started':
      return { ...state, running: true, activeRunId: event.runId };
    case 'text_delta': {
      const last = state.items[state.items.length - 1];
      if (last && last.kind === 'message' && last.role === 'assistant' && last.streaming) {
        const items = state.items.slice(0, -1).concat({ ...last, text: last.text + event.delta });
        return { ...state, items };
      }
      const items = state.items.concat({
        kind: 'message',
        id: nextId('m'),
        role: 'assistant',
        text: event.delta,
        streaming: true,
      });
      return { ...state, items };
    }
    case 'thinking_delta': {
      const last = state.items[state.items.length - 1];
      if (last && last.kind === 'message' && last.role === 'assistant' && last.streaming) {
        const items = state.items
          .slice(0, -1)
          .concat({ ...last, thinking: (last.thinking ?? '') + event.delta });
        return { ...state, items };
      }
      const items = state.items.concat({
        kind: 'message',
        id: nextId('m'),
        role: 'assistant',
        text: '',
        thinking: event.delta,
        streaming: true,
      });
      return { ...state, items };
    }
    case 'tool_call_started': {
      // 按 callId upsert：恢复轮 RESUME HELD CALLS 重派挂起调用时，先落定的
      // held/unknown 卡重激活回 running（否则重派产生重复卡/死卡）
      const idx = state.items.findIndex(
        (it): it is Extract<UiItem, { kind: 'tool' }> =>
          it.kind === 'tool' && it.callId === event.callId,
      );
      const target = idx !== -1 ? state.items[idx] : undefined;
      if (target !== undefined && target.kind === 'tool') {
        const items = state.items.slice();
        items[idx] = { ...target, status: 'running', summary: '' };
        return { ...state, items };
      }
      const items = state.items.concat({
        kind: 'tool',
        id: nextId('t'),
        callId: event.callId,
        tool: event.tool,
        status: 'running',
        summary: '',
      });
      return { ...state, items };
    }
    case 'tool_call_finished': {
      const items = state.items.map((it) =>
        it.kind === 'tool' && it.callId === event.callId
          ? {
              ...it,
              status: event.isError ? ('failed' as const) : ('ok' as const),
              summary: event.summary,
            }
          : it,
      );
      return { ...state, items };
    }
    case 'approval_requested':
      // 停靠落定（真机"同时转圈"根因）：审批等待期任何 in-flight 工具卡都不是
      // 运行态——落 held 中性态（恢复轮 RESUME HELD CALLS 重派时经 started
      // upsert 重激活回 running），与审批条并存不再呈假活动
      return {
        ...state,
        pendingApproval: {
          runId: event.runId,
          callId: event.functionCallId,
          tool: event.tool,
          preview: event.preview,
        },
      };
    case 'context_usage':
      return {
        ...state,
        usage: { used: Number(event.used), window: Number(event.window) },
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
    case 'subagent_waiting_approval':
    case 'subagent_finished':
      // 子代理状态卡增量刷新（协议 v4 三变体统一全快照字段——按 id upsert，
      // 零消息流侵入；终态徽标由快照 status 承载，前端无推断）。同款裁决：
      // launches+adk_runs 事实源，重进经 GET 回读（subagents_loaded）
      return {
        ...state,
        subagents: { ...state.subagents, [event.subagent.id]: event.subagent },
      };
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
      return state; // artifact 走附件链接（Task 8 组件消费）
    case 'steer_accepted':
      // steer 注入确认：composer 上方轻量内联提示（3 秒自动消退，组件侧计时消账）
      return {
        ...state,
        steerNote: { id: nextId('s'), text: event.note },
      };
    case 'run_finished':
      return {
        ...state,
        running: false,
        activeRunId: null,
        items: endStreaming(state.items),
        pendingApproval: null,
      };
    case 'run_error': {
      const items = endStreaming(state.items).concat({
        kind: 'run_error',
        id: nextId('e'),
        envelope: event.envelope,
      });
      return { ...state, running: false, activeRunId: null, items, pendingApproval: null };
    }
    case 'run_interrupted':
      return {
        ...state,
        running: false,
        activeRunId: null,
        items: endStreaming(state.items),
        // 挂起等待审批的收尾（reason=RUN_HELD_REASON，wire RUN_HELD_REASON 对齐）
        // 不清卡：审批卡存活到回填后的 resume run；真实中断（用户取消/上游中断）
        // 仍然清卡（后端已随非挂起收尾清空等待表，留卡只会 4101）
        pendingApproval: event.reason === RUN_HELD_REASON ? state.pendingApproval : null,
      };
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

/** 长文本截断（审批回放 preview 派生用）。 */
function clipText(s: string, max: number): string {
  return s.length > max ? `${s.slice(0, max)}…` : s;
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
 * 其余：thinking 并入下一条 assistant（无宿主则丢弃）；codec tool_call 行伴随
 * 叙述与紧随 message 行同文本去重（真机 01a24dcf 行 3/4、10/11）；compacted/
 * model_switched 渲染分隔条；approval_requested 业务行渲染已结算静态行；
 * run_started/finished/interrupted/usage/checkpoint/steer/artifact 不渲染。
 */
export function replayToItems(events: EventDto[]): UiItem[] {
  const items: UiItem[] = [];
  // callId → items 下标（result 回填寻址）
  const callIndex = new Map<string, number>();
  // 已结算 callId（双形态去重：同一次调用的 codec result 行 + 业务 result 行并存
  // ——先到者回填，后到者跳过；resume 重放的同 callId result 行同口径）
  const settledCalls = new Set<string>();
  // codec THINKING 行挂起正文（并入下一条 assistant 消息）
  let pendingThinking = '';
  // codec tool_call 行挂起叙述（text=模型伴随正文——与紧随 message 行同文本去重：
  // 相同则丢叙述保留 message 行，不同/无紧随则叙述独立成气泡。真机 01a24dcf 行 3/4、10/11）
  let pendingNarration = '';

  const flushNarration = () => {
    if (!pendingNarration) return;
    items.push({
      kind: 'message',
      id: `n-${items.length}`,
      role: 'assistant',
      text: pendingNarration,
    });
    pendingNarration = '';
  };

  const pushToolCall = (callId: string, rawName: string, argsText: string) => {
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
    // 双形态/result 重放去重：同 callId 已结算直接跳过（不产生第二张卡）
    if (settledCalls.has(callId)) return;
    const idx = callIndex.get(callId);
    settledCalls.add(callId);
    // 确认挂起中间态（response status=confirmation_pending，adk-core 同口径）：
    // 等待用户决定语义而非工具失败——统一落 held 中性态（"等待用户回答"）。
    // 覆盖两类旧行据：业务行 C2 修复前 isError=true 落库、codec 行无 isError
    // 字段仅 error 键误判——原实现均渲染红色失败卡（用户实测死锁链一环）
    const status = isConfirmationPendingResponse(response)
      ? ('held' as const)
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
        };
        return;
      }
    }
    // 孤儿 result（call 行未落库）：直接落终态项
    items.push({
      kind: 'tool',
      id: `t-${items.length}-${callId}`,
      callId,
      tool: deriveToolLabel(rawName, argsText),
      status,
      summary,
      args: argsText || undefined,
    });
  };

  for (const ev of events) {
    const meta = ev.meta ?? null;
    switch (ev.kind) {
      case 'message': {
        if (ev.role === 1) {
          // 空 user 行过滤（resume 落库的空行——真机 ordinal 30）：不渲染不冲刷挂起面
          if (!(ev.text ?? '').trim()) break;
          // user 气泡前的挂起 thinking 无宿主（thinking 恒属于其后 assistant）——丢弃；
          // 挂起叙述（codec 行伴随正文）在 user 行前仍 flush 渲染（防丢内容）
          pendingThinking = '';
          flushNarration();
          items.push({
            kind: 'message',
            id: `o-${ev.ordinal}`,
            role: 'user',
            text: ev.text ?? '',
          });
        } else if (ev.role === 2) {
          const text = ev.text ?? '';
          // 占位句历史行过滤（"Tool confirmation required for ..."——后端抑制只管新增）
          if (isPlaceholderConfirmation(text)) break;
          // codec 行叙述去重：紧随 message 行同文本 → 丢叙述保留 message 行；
          // 不同文本 → 叙述先行（flush）再渲染 message 行
          if (pendingNarration) {
            if (pendingNarration === text) {
              pendingNarration = '';
            } else {
              flushNarration();
            }
          }
          if (!text && !pendingThinking) break; // 空气泡守卫：text/thinking 全空不渲染
          items.push({
            kind: 'message',
            id: `o-${ev.ordinal}`,
            role: 'assistant',
            text,
            thinking: pendingThinking || undefined,
          });
          pendingThinking = '';
        }
        break;
      }
      case 'tool_call': {
        if (businessCallIdOf(meta) !== null) {
          // 业务行（role4，meta {callId, args}）：text=工具名——挂起叙述先 flush
          flushNarration();
          const m = (meta ?? {}) as Record<string, unknown>;
          const argsText = argsToText(m['args']);
          pushToolCall(businessCallIdOf(meta)!, ev.text ?? '', argsText);
        } else if (isCodecRowMeta(meta)) {
          // codec 行（role2，meta.actions 存在）：text=模型伴随正文挂起（与紧随
          // message 行去重），每个 FunctionCall part 一张工具卡
          if (pendingNarration) flushNarration();
          pendingNarration = (ev.text ?? '').trim();
          for (const call of codecCallsOf(meta)) {
            pushToolCall(call.callId, call.name, call.argsText);
          }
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
              res.response,
              deriveResultSummary(res.response),
            );
          }
        }
        break;
      }
      case 'thinking': {
        // THINKING 行正文：codec 行在 meta.parts（text 列为 None）；业务行在 text 列
        const piece = isCodecRowMeta(meta) ? codecThinkingOf(meta) : (ev.text ?? '');
        if (piece) pendingThinking = pendingThinking ? `${pendingThinking}\n${piece}` : piece;
        break;
      }
      case 'compacted':
        flushNarration();
        items.push({ kind: 'divider', id: `o-${ev.ordinal}`, variant: 'compacted' });
        break;
      case 'model_switched': {
        flushNarration();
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
        flushNarration();
        const argsObj =
          m['args'] && typeof m['args'] === 'object' && !Array.isArray(m['args'])
            ? (m['args'] as Record<string, unknown>)
            : null;
        const question = extractAskQuestion(argsObj);
        const preview = question || argsToText(m['args']) || ev.text || '';
        // 落库行 meta.functionCallId（与 SSE 事件/等待表同键）：恢复链去重锚——
        // 该 callId 仍在等待表时灰条隐藏、由底部恢复交互卡承载（防双渲染）
        const callId = m['functionCallId'];
        items.push({
          kind: 'approval_replay',
          id: `o-${ev.ordinal}`,
          callId: typeof callId === 'string' && callId ? callId : undefined,
          tool: ev.text ?? 'unknown',
          preview: clipText(preview, 160),
        });
        break;
      }
      case 'run_error':
        // 落库形态（translate.rs row_lifecycle）：meta 仅 {runId}，真实错误 message 在 text 列
        flushNarration();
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
        // run_started/run_finished/run_interrupted/usage/checkpoint/steer/artifact
        // 不渲染（状态条/附件链接承担）
        break;
    }
  }
  // 收尾：未消费的 codec 挂起叙述独立成气泡（无紧随 message 行场景防丢内容）
  flushNarration();
  return items;
}

export type ChatAction =
  | { type: 'apply'; event: SseEvent }
  // reset 承担回放装载成功终态（loaded=true；loadFailed 清零）
  | { type: 'reset'; items: UiItem[] }
  // attachments（可选）：已上传附件元数据随 optimistic 气泡落位（当轮实时显示；
  // 空数组归一 undefined 保持无附件项形态与历史一致）
  | { type: 'optimistic_user'; text: string; attachments?: MessageAttachment[] }
  | { type: 'approval_done' }
  // 回放装载失败终态（loaded=true + loadFailed=true）：MessageList 渲染错误横幅
  //（请求期骨架屏由 loaded=false 承载）
  | { type: 'replay_failed' }
  // steer 内联提示消账（组件侧 3 秒计时到期触发）
  | { type: 'steer_note_dismiss' }
  // goal 快照回读装载（useGoalSnapshot：GET 一次；null = 会话未设置目标）
  | { type: 'goal_loaded'; goal: GoalSnapshot | null }
  // board 通知条关闭（用户点 × 主动消账——通知信号不持久化，重进会话即消失）
  | { type: 'board_notice_dismiss' }
  // 子代理列表回读装载（useSubagentSnapshots：GET 一次；空数组 = 会话无子代理，
  // 同时承担重进会话时清空旧 map 的语义——goal_loaded 先例同款）
  | { type: 'subagents_loaded'; subagents: SubagentSnapshot[] }
  | { type: 'noop' };

export function chatReducer(state: ChatState, action: ChatAction): ChatState {
  switch (action.type) {
    case 'apply':
      return applySseEvent(state, action.event);
    case 'reset':
      // 装载成功终态：initialChatState 重建（goal/subagents 由各自 loaded action
      // 重新注入）+ loaded 置位（骨架屏收敛）
      return { ...initialChatState, loaded: true, items: action.items };
    case 'optimistic_user':
      return {
        ...state,
        items: state.items.concat({
          kind: 'message',
          id: nextId('m'),
          role: 'user',
          text: action.text,
          attachments: action.attachments?.length ? action.attachments : undefined,
        }),
      };
    case 'approval_done':
      return { ...state, pendingApproval: null };
    case 'replay_failed':
      return { ...state, loaded: true, loadFailed: true };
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
