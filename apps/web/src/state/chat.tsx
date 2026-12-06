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

export interface MessageItem {
  kind: 'message';
  id: string;
  role: 'user' | 'assistant';
  text: string;
  thinking?: string;
  streaming?: boolean;
}

export interface ToolCallItem {
  kind: 'tool';
  id: string;
  callId: string;
  tool: string;
  status: 'running' | 'ok' | 'failed';
  summary: string;
}

export interface ErrorItem {
  kind: 'run_error';
  id: string;
  envelope: ErrorEnvelope;
}

export type UiItem = MessageItem | ToolCallItem | ErrorItem;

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
  // 活跃 run 幂等键：审批等反向 REST（POST /runs/{id}/approve）的寻址来源
  activeRunId: string | null;
  // 归一点在 reducer：wire 生成物 context_usage 的 used/window 为 bigint，Number()
  // 转 number 后入 UI 状态，UsageBar 直接消费
  usage: { used: number; window: number } | null;
  // callId = SSE functionCallId（审批寻址统一键）：approve 回填以此寻址桥登记的
  // pending；runId 仅作展示关联（终审 F1 修复——此前只能以 runId 寻址，后端查无
  // pending 落 4101 假回执，桥超时 Deny）
  pendingApproval: { runId: string; callId: string; tool: string; preview: string } | null;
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
  activeRunId: null,
  usage: null,
  pendingApproval: null,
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
  return items.map((it) =>
    it.kind === 'message' && it.streaming ? { ...it, streaming: false } : it,
  );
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
      return state; // 压缩提示由 UsageBar 显示，不产生消息项
    case 'artifact_created':
    case 'steer_accepted':
      return state; // artifact 走附件链接（Task 8 组件消费）；steer 提示由 Composer 内联展示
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

/** 历史回放：终态 session_events → UI 项（增量游标语义见 GET events?cursor=）。 */
export function replayToItems(events: EventDto[]): UiItem[] {
  const items: UiItem[] = [];
  for (const ev of events) {
    const meta = (ev.meta ?? {}) as Record<string, unknown>;
    if (ev.kind === 'message' && (ev.role === 1 || ev.role === 2)) {
      items.push({
        kind: 'message',
        id: `o-${ev.ordinal}`,
        role: ev.role === 1 ? 'user' : 'assistant',
        text: ev.text ?? '',
      });
    } else if (ev.kind === 'tool_call' || ev.kind === 'tool_result') {
      // 落库形态（translate.rs row_json，行 140-144/162-165）：工具名在 text 列；
      // meta 仅 {callId, args} / {callId, response, isError}——SSE 的 tool/summary
      // 字段不落库，tool_result 状态由 isError 判定而非恒 ok
      items.push({
        kind: 'tool',
        id: `o-${ev.ordinal}`,
        callId: String(meta['callId'] ?? `unknown-${ev.ordinal}`),
        tool: ev.text ?? 'unknown',
        status:
          ev.kind === 'tool_result' ? (meta['isError'] === true ? 'failed' : 'ok') : 'running',
        summary: '',
      });
    } else if (ev.kind === 'run_error') {
      // 落库形态（translate.rs row_lifecycle，行 30-41）：meta 仅 {runId}，
      // 真实错误 message 在 text 列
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
    }
    // thinking/usage/compacted/artifact/steer/run_started/run_finished/run_interrupted/approval_requested
    // 在回放视图不单独成项（thinking 并入相邻 assistant 消息、usage 并入状态条、
    // approval 回放时已不可交互）。
  }
  return items;
}

export type ChatAction =
  | { type: 'apply'; event: SseEvent }
  | { type: 'reset'; items: UiItem[] }
  | { type: 'optimistic_user'; text: string }
  | { type: 'approval_done' }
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
      return { ...initialChatState, items: action.items };
    case 'optimistic_user':
      return {
        ...state,
        items: state.items.concat({
          kind: 'message',
          id: nextId('m'),
          role: 'user',
          text: action.text,
        }),
      };
    case 'approval_done':
      return { ...state, pendingApproval: null };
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
