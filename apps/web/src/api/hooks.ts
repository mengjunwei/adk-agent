// 会话加载与 run 流消费 hooks。
// 渲染链（设计 §4.2）：token → rAF 合帧（本文件 buffer）→ reducer setState
//   → Streamdown 块级 memo（Task 7）→ TanStack Virtual 虚拟滚动（Task 7）。
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ApiClient } from '@/api/client';
import type { EventDto, GoalSnapshot, Page, SessionDto, SubagentSnapshot, SseEvent } from '@/api/types';
import { replayToItems, useChatDispatch } from '@/state/chat';

export function useSession(
  client: ApiClient,
  sessionId: string,
): { session: SessionDto | null; reload: () => Promise<void> } {
  const dispatch = useChatDispatch();
  // 偏差说明：brief 原稿用 useRef 存 session 并在 render 期读 ref.current，
  // 违反 react-hooks/refs（v7）规则，按等价行为改用 useState。
  const [session, setSession] = useState<SessionDto | null>(null);
  // 偏差说明：brief 的 useReload 自定义 hook（含文件中部 import）与 hooks lint 冲突，
  // 按 brief 注释授权内联为单个 useState 计数器，行为不变。
  const [tick, setTick] = useState(0);
  const reload = useCallback(async () => setTick((v) => v + 1), []);
  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const dto = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        // 事件回放游标为 string 透传（phase4 定稿 Page.next_cursor: Option<String>），空串=从头回放
        const page = await client.httpFetch<Page<EventDto>>(
          `/api/sessions/${sessionId}/events?cursor=`,
        );
        if (!alive) return;
        setSession(dto);
        dispatch({ type: 'reset', items: replayToItems(page.items) });
      } catch {
        // 装载失败终态：loaded 置位收骨架屏，MessageList 渲染错误横幅
        //（失败明细随 GET 重试刷新——reload 入口见会话列表页）
        if (alive) dispatch({ type: 'replay_failed' });
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId, dispatch, tick]);
  return { session, reload };
}

/**
 * goal 快照回读装载（Task 10）：挂载/会话切换 GET 一次（goals 表唯一事实源——
 * goal 事件不落 session_events，重进经回读重建；后续实时性由 SSE GoalUpdated
 * 经 reducer goal_updated 分支承担）。enabled=false（health capabilities 无 goal
 * 能力位：未启用或装配降级）不请求——端点兜底 404，避免必然失败的噪音请求。
 * 无 goal 时服务端以空信封 data={} 承载"未设置"语义 → 归一 null。
 */
export function useGoalSnapshot(client: ApiClient, sessionId: string, enabled: boolean): void {
  const dispatch = useChatDispatch();
  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    void (async () => {
      try {
        const data = await client.httpFetch<GoalSnapshot | Record<string, never>>(
          `/api/sessions/${sessionId}/goal`,
        );
        if (!alive) return;
        const goal =
          data !== null && typeof data === 'object' && 'goalId' in data
            ? (data as GoalSnapshot)
            : null;
        dispatch({ type: 'goal_loaded', goal });
      } catch {
        // 回读失败不阻断会话页：状态卡降级为不显示，SSE 推送仍可补装载
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId, enabled, dispatch]);
}

/**
 * 子代理列表回读装载（subagent P3 Task 6）：挂载/会话切换 GET 一次
 * （launches+adk_runs 事实源——subagent 事件不落 session_events，重进经回读
 * 重建；后续实时性由 SSE 三变体经 reducer subagent_* 分支承担）。enabled=false
 * （health capabilities 无 subagent 能力位：kill switch 未启用或装配降级）不
 * 请求——避免必然失败的噪音请求。空数组 hydrate 兼承担清空语义（会话无子代理）。
 */
export function useSubagentSnapshots(
  client: ApiClient,
  sessionId: string,
  enabled: boolean,
): void {
  const dispatch = useChatDispatch();
  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    void (async () => {
      try {
        const list = await client.httpFetch<SubagentSnapshot[]>(
          `/api/sessions/${sessionId}/subagents`,
        );
        if (!alive) return;
        dispatch({ type: 'subagents_loaded', subagents: Array.isArray(list) ? list : [] });
      } catch {
        // 回读失败不阻断会话页：状态卡降级为不显示，SSE 推送仍可补装载
        //（Task 5 端点合入前必然 404——静默兜底正是并行期的预期路径）
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId, enabled, dispatch]);
}

export interface UseRunStreamResult {
  start(prompt: string): Promise<void>;
  steer(text: string): Promise<void>;
  cancel(): void;
}

/** 等待表恢复项（GET /api/sessions/{id}/approvals 只读投影的最小消费面——
 * runFinished/ask-answer/approve 回填后由调用方 remove 消账）。 */
export interface PendingApprovalRow {
  callId: string;
  tool: string;
  preview: string;
}

/**
 * 审批等待态服务端恢复 hook（架构级断点修复）：pendingApproval 是 SSE 内存态，
 * 刷新页面即丢——ask_user 提问后刷新，输入框消失、问题永远无法回答（死锁链）。
 * 恢复源 = 服务端等待表（GET /api/sessions/{id}/approvals → {approvals:
 * [{requestId, callId, tool, preview, createdAt}]}，callId 与 SSE functionCallId /
 * 审批回填双寻址同键）。
 *
 * 拉取时机（runEnded = !state.running）：挂载/会话切换必拉（刷新态重建交互卡）；
 * run 结束（run_finished/run_interrupted/run_error，runEnded false→true）补拉一次
 * （resume 消费决定后等待表可能浮现新挂起项）；run 开始（true→false）与其余同值
 * 重跑不拉。请求失败静默——恢复链是兜底通道，不打断会话页主流程。
 */
export function usePendingApprovals(
  client: ApiClient,
  sessionId: string,
  runEnded: boolean,
): { pending: PendingApprovalRow[]; remove: (callId: string) => void } {
  const [pending, setPending] = useState<PendingApprovalRow[]>([]);
  const remove = useCallback((callId: string) => {
    setPending((list) => list.filter((a) => a.callId !== callId));
  }, []);
  // 拉取时机裁决基线：null=挂载首跑；{sessionId, runEnded}=上次 effect 运行面
  const prevRef = useRef<{ sessionId: string; runEnded: boolean } | null>(null);
  useEffect(() => {
    const prev = prevRef.current;
    prevRef.current = { sessionId, runEnded };
    const mountOrSwitch = prev === null || prev.sessionId !== sessionId;
    const runEnd = prev !== null && prev.sessionId === sessionId && !prev.runEnded && runEnded;
    if (!mountOrSwitch && !runEnd) return;
    let alive = true;
    // StrictMode 双跑修正（评审 I1）：cleanup 回滚基线——首跑结果被 alive 丢弃后
    // 第二跑以同一基线重放（否则挂载首拉永久丢失，恢复卡 dev 下永不出现）
    void (async () => {
      try {
        const data = await client.httpFetch<{ approvals?: unknown }>(
          `/api/sessions/${sessionId}/approvals`,
        );
        if (!alive) return;
        const rows = Array.isArray(data?.approvals) ? data.approvals : [];
        setPending(
          rows.flatMap((raw): PendingApprovalRow[] => {
            if (!raw || typeof raw !== 'object') return [];
            const o = raw as Record<string, unknown>;
            const callId = typeof o['callId'] === 'string' ? o['callId'] : '';
            if (!callId) return [];
            return [
              {
                callId,
                tool: typeof o['tool'] === 'string' ? o['tool'] : 'unknown',
                preview: typeof o['preview'] === 'string' ? o['preview'] : '',
              },
            ];
          }),
        );
      } catch {
        // 恢复链失败静默（不阻断会话页；下次拉取时机自动重试）
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId, runEnded]);
  return { pending, remove };
}

/** rAF 合帧调度：测试环境无 rAF 时退化为定时器批次。 */
function scheduleFlush(flush: () => void): () => void {
  if (typeof requestAnimationFrame === 'function') {
    const id = requestAnimationFrame(() => flush());
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(() => flush(), 16);
  return () => clearTimeout(id);
}

export function useRunStream(
  client: ApiClient,
  sessionId: string,
  opts: { onFinished?: () => void } = {},
): UseRunStreamResult {
  const dispatch = useChatDispatch();
  const bufferRef = useRef<{ text: string; thinking: string }>({ text: '', thinking: '' });
  const cancelFlushRef = useRef<(() => void) | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  // 卸载清理：中断在途流并取消挂起的合帧帧（帧回调在卸载后不应再触发 dispatch）
  useEffect(() => {
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
      if (cancelFlushRef.current) {
        cancelFlushRef.current();
        cancelFlushRef.current = null;
      }
    };
  }, []);

  const flush = useCallback(
    (controller: AbortController) => {
      const buf = bufferRef.current;
      if (buf.text.length === 0 && buf.thinking.length === 0) return;
      if (buf.text.length > 0) {
        dispatch({ type: 'apply', event: { type: 'text_delta', delta: buf.text } as SseEvent });
        buf.text = '';
      }
      if (buf.thinking.length > 0) {
        dispatch({
          type: 'apply',
          event: { type: 'thinking_delta', delta: buf.thinking } as SseEvent,
        });
        buf.thinking = '';
      }
      void controller; // 保留参数位以便未来按流身份丢弃过期帧
    },
    [dispatch],
  );

  const start = useCallback(
    async (prompt: string) => {
      // 跨 run 隔离：清零上一 run 可能残留的增量缓冲，并取消其挂起的合帧帧
      //（流异常中断时 buffer 不经 flush，直接复用会把残留拼进本次 run 的消息）
      if (cancelFlushRef.current) {
        cancelFlushRef.current();
        cancelFlushRef.current = null;
      }
      bufferRef.current.text = '';
      bufferRef.current.thinking = '';
      const controller = new AbortController();
      abortRef.current = controller;
      // 空文本 run = 审批回填后的 resume（框架 RESUME HELD CALLS 语义：空 user turn
      // 不入历史、恢复已决的挂起调用）——不产 optimistic 气泡，避免 UI 出现空消息
      if (prompt.length > 0) {
        dispatch({ type: 'optimistic_user', text: prompt });
      }
      await client.sseFetch(`/api/sessions/${sessionId}/run`, {
        // 请求体对齐 wire::dto::RunRequest：messages 数组（RunMessage{role,text}），无 prompt 字段
        json: { messages: [{ role: 'user', text: prompt }] },
        signal: controller.signal,
        onEvent: (event: SseEvent) => {
          if (event.type === 'text_delta') {
            bufferRef.current.text += event.delta;
          } else if (event.type === 'thinking_delta') {
            bufferRef.current.thinking += event.delta;
          } else {
            // 非增量事件先冲刷缓冲保证顺序，再直接派发；cancel 后必须把引用置回
            // null，否则后续 `!cancelFlushRef.current` 恒 false，delta 不再被合帧调度
            if (cancelFlushRef.current) {
              cancelFlushRef.current();
              cancelFlushRef.current = null;
            }
            flush(controller);
            dispatch({ type: 'apply', event });
            if (
              event.type === 'run_finished' ||
              event.type === 'run_error' ||
              event.type === 'run_interrupted'
            ) {
              opts.onFinished?.();
            }
            return;
          }
          if (!cancelFlushRef.current) {
            cancelFlushRef.current = scheduleFlush(() => {
              cancelFlushRef.current = null;
              flush(controller);
            });
          }
        },
      });
    },
    [client, sessionId, dispatch, flush, opts],
  );

  const steer = useCallback(
    async (text: string) => {
      // 请求体对齐 wire::dto::SteerRequest（phase3 定稿载荷字段为 content）
      await client.httpFetch(`/api/sessions/${sessionId}/steer`, { json: { content: text } });
    },
    [client, sessionId],
  );

  const cancel = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    void client.httpFetch(`/api/sessions/${sessionId}/cancel`, { json: {} });
  }, [client, sessionId]);

  return { start, steer, cancel };
}
