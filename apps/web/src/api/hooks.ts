// 会话加载与 run 流消费 hooks。
// 渲染链（设计 §4.2）：token → rAF 合帧（本文件 buffer）→ reducer setState
//   → Streamdown 块级 memo（Task 7）→ TanStack Virtual 虚拟滚动（Task 7）。
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type Dispatch } from 'react';
import type { ApiClient } from '@/api/client';
import { ApiError } from '@/api/client';
import type {
  EventDto,
  GoalSnapshot,
  Page,
  SessionDto,
  SubagentSnapshot,
  SseEvent,
} from '@/api/types';
import {
  replayToItems,
  upsertInteractionItem,
  settleInteractionFromSummary,
  useChatDispatch,
  type ChatAction,
  type MessageAttachment,
  type UiItem,
} from '@/state/chat';

export function useSession(
  client: ApiClient,
  sessionId: string,
): { session: SessionDto | null; reload: () => Promise<void> } {
  const dispatch = useChatDispatch();
  // 偏差说明：brief 原稿用 useRef 存 session 并在 render 期读 ref.current，
  // 违反 react-hooks/refs（v7）规则，按等价行为改用 useState。
  // 装载结果带 sessionId 键（P1 审计 #4）：切换会话时旧装载结果按键失配归 null
  // ——不闪旧会话标题（渲染期判别，effect 内无需同步 setState）
  const [loaded, setLoaded] = useState<{ sid: string; dto: SessionDto | null }>({
    sid: '',
    dto: null,
  });
  // 偏差说明：brief 的 useReload 自定义 hook（含文件中部 import）与 hooks lint 冲突，
  // 按 brief 注释授权内联为单个 useState 计数器，行为不变。
  const [tick, setTick] = useState(0);
  const reload = useCallback(async () => setTick((v) => v + 1), []);
  useEffect(() => {
    // 切换即归零（P1 审计 #4）：effect body 同步 dispatch，切换首帧就是骨架屏
    //（回放请求在途期间不残留上一会话的 items/loaded——旧内容既可见又可操作的
    // 过渡态缺陷根治）；session 标题经装载结果键判别同口径归零。tick 重装载同
    // 口径：重新装载期清空+骨架，回包后重建
    dispatch({ type: 'session_switching' });
    let alive = true;
    void (async () => {
      try {
        const dto = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        // 事件回放游标链路（真机根修：单页拉取在事件超页容量后截断历史——末段
        // run_finished 缺失使轮次头悬空成「工作中」、尾部轮次整段消失；与子代理
        // 面板装载同款游标续拉循环，完整回放全量事件）
        const all: EventDto[] = [];
        let cursor = '';
        for (let page = 0; page < 100; page += 1) {
          const res = await client.httpFetch<Page<EventDto>>(
            `/api/sessions/${sessionId}/events?cursor=${cursor}&limit=200`,
          );
          all.push(...res.items);
          const next = res.nextCursor ?? '';
          if (res.items.length < 200 || next === '' || next === cursor) break;
          cursor = next;
        }
        if (!alive) return;
        setLoaded({ sid: sessionId, dto });
        dispatch({ type: 'reset', items: replayToItems(all) });
        // 回放恢复用量（审计 P2）：最后一条 USAGE 行 meta.total/window → 圆环数据源
        const lastUsage = [...all].reverse().find((e) => e.kind === 'usage');
        const meta = lastUsage?.meta as { total?: number; window?: number } | undefined;
        if (
          meta &&
          typeof meta.total === 'number' &&
          typeof meta.window === 'number' &&
          meta.window > 0
        ) {
          dispatch({ type: 'usage_restore', used: meta.total, window: meta.window });
        }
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
  // 会话键失配（切换在途/装载失败未回填）→ null：标题回落会话 id 兜底
  return { session: loaded.sid === sessionId ? loaded.dto : null, reload };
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
 *
 * **runEnded 补拉臂（G1，调查报告 subagent-ui-state-report §3）**：主回合结束
 * （run_finished/run_interrupted/run_error → runEnded false→true）补拉一次——
 * SubagentStarted 是 spawn 异步旁路推送（BusSubagentSink），主 run 快速收尾时
 * 该帧可落在流关闭之后（竞态窗）：state.subagents 空 → pill 不渲染，与「主回合
 * 已结束而子代理在途、UI 却空闲」的 owner 真机主诉（会话 01a2c72d）吻合。
 * runEnded 时机回读事实源 → subagents_loaded 整表替换 → pill 立即在位/刷新。
 * 时机判定照抄 usePendingApprovals（prevRef + mountOrSwitch/runEnd 判定式），
 * StrictMode 面不同：无 cleanup 基线回滚（回滚装置在 runEnded deps 沿会把基线
 * 打回 null 误判挂载多拉）——首跑响应幂等派发 + 第二跑 prev 命中跳过即闭环。
 *
 * **notice 到达自动刷新（steer_accepted 消费）**：refresh 供宿主页在 steerNote
 * 置位时调用——子代理 Steered 臂回报注入父活跃轮后，框架步边界消费即发
 * SteerAccepted（agent/translate.rs steering marker），该帧到达=回报已进本轮；
 * 此刻补拉快照使 pill 收敛服务端事实（完成子代理翻「已结束」）。用户手动
 * steer 同帧同语义，同值幂等 GET 无害。
 *
 * **B3 空闲期通道（item 337 落地，替代本注释原 P2 预留的探针/挂流方案）**：
 * 活跃期由 useSessionEventTail 对父会话 events 做游标续拉（Queued 臂 notice 轮
 * 的通知/正文行落库不经 bus，游标续拉是唯一实时取回通道），每 tick 顺带
 * onTick 回调刷新快照（waitingForHuman 停靠不经 session_events，快照刷新独立
 * 于续拉事件）——见该 hook 注释。
 */
export function useSubagentSnapshots(
  client: ApiClient,
  sessionId: string,
  enabled: boolean,
  runEnded: boolean,
): { refresh: () => void } {
  const dispatch = useChatDispatch();
  // 会话现行指针：切换后作废在途回读（旧会话响应不得写入新会话快照表——refresh
  // 通道无 effect cleanup 可依赖，响应落点以「发起时 sessionId == 现行 sessionId」
  // 判别）。不采用 gen 递增/基线回滚装置：两者都会把 StrictMode 双挂载或 runEnded
  // deps 沿的首跑响应误作废/误重放（挂载首拉丢失）——sessionRef 比对对两条沿都
  // 无感（同会话首跑响应幂等派发，第二跑 prev 命中跳过即可）
  const sessionRef = useRef(sessionId);
  useEffect(() => {
    sessionRef.current = sessionId;
  }, [sessionId]);
  const load = useCallback(() => {
    if (!enabled) return;
    const sid = sessionId;
    void (async () => {
      try {
        const list = await client.httpFetch<SubagentSnapshot[]>(`/api/sessions/${sid}/subagents`);
        if (sessionRef.current !== sid) return;
        dispatch({ type: 'subagents_loaded', subagents: Array.isArray(list) ? list : [] });
      } catch {
        // 回读失败不阻断会话页：状态卡降级为不显示，SSE 推送仍可补装载
        //（Task 5 端点合入前必然 404——静默兜底正是并行期的预期路径）
      }
    })();
  }, [client, sessionId, enabled, dispatch]);
  // 拉取时机裁决基线：null=挂载首跑；{sessionId, enabled, runEnded}=上次 effect 运行面。
  // 无 cleanup 回滚（见 sessionRef 注）——StrictMode 双挂载首跑已派发，第二跑 prev
  // 命中跳过；run 开始沿（true→false）无 fetch 无重拉
  const prevRef = useRef<{ sessionId: string; enabled: boolean; runEnded: boolean } | null>(null);
  useEffect(() => {
    const prev = prevRef.current;
    prevRef.current = { sessionId, enabled, runEnded };
    const mountOrSwitch =
      prev === null || prev.sessionId !== sessionId || prev.enabled !== enabled;
    const runEnd = prev !== null && prev.sessionId === sessionId && !prev.runEnded && runEnded;
    if (!mountOrSwitch && !runEnd) return;
    load();
  }, [client, sessionId, enabled, runEnded, load]);
  const refresh = useCallback(() => {
    load();
  }, [load]);
  return { refresh };
}

/**
 * 子代理快照七态的终态判定（R2-I2）：实现单源在 utils/subagentRows（item 337
 * 起——派生层 D-6 轮次头同用；此处再导出保持既有 import 面兼容）。
 */
export { isTerminalSubagentStatus } from '@/utils/subagentRows';

/**
 * 尾部悬挂 running 轮次头收尾（Q4；R2-I2 收尾前提改挂快照状态）：面板回放是
 * 快照装载（SSE 增流只转发工具事件、无 run 终态帧），末段 run_started 之后无
 * 终态行时轮次头停留在 running——崩溃/中断轮的悬挂态，面板呈"仍在工作"假
 * 活动。末段头落 interrupted（已停止）收尾；已完成段（done/interrupted/plain）
 * 不动，中间态由事件序自然闭合。
 * 调用前提（R2-I2）：子代理快照终态（isTerminalSubagentStatus）才收尾——
 * 运行中打开面板（F2 核心场景）时子频道轮次头是真实活动，误标"已停止"会与
 * 面板头的"运行中"同屏矛盾。收尾从装载期一次性应用改为 SubagentSessionPanel
 * 渲染层按快照状态派生（快照态变化即收敛，无需重拉事件）。
 */
export function closeDanglingRunningTurnHead(items: UiItem[]): UiItem[] {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i];
    if (it?.kind === 'turn_head') {
      if (it.state !== 'running') return items;
      const next = items.slice();
      next[i] = { ...it, state: 'interrupted' as const };
      return next;
    }
  }
  return items;
}

/**
 * 子会话事件装载 + 实时增流 hook（F2 分屏面板 SSE 增流）：右侧子会话面板的
 * 数据源。挂载/childSessionId 变更 GET `/api/sessions/{childUuid}/events?cursor=`
 * 游标循环拉全快照（childUuid = 快照 sessionId 剥 `subagent-` 前缀——http-api
 * 会话域 Path<Uuid> 不识别前缀，c125be1 链接批实证），行经 replayToItems 派生
 * 为 UI 项（与父会话回放同一管线——工具卡/报告全文同形态渲染）。
 * childSessionId=null（面板关闭）不请求不订阅。
 *
 * **实时增流（F2，登记项落地）**：GET /api/sessions/{childUuid}/events/stream
 * 订阅子会话频道（bus 直通 SSE——后端 forwarder 子会话轮工具事件转发面），
 * tool_call_started/finished 事件增量 upsert 进 items（MessageList 复用渲染零
 * 改动）。时序裁决「订阅先于装载」：订阅先挂（事件先缓冲），快照装载完成后
 * 缓冲一次性 flush——装载 GET 与订阅建立之间的事件零丢失（run_stream 恢复链
 * 同款反向时序论证）；装载终态（成功/失败）后转 live 模式直达。装载失败时
 * 缓冲增量仍可见（有总比无好）。
 * 子会话审批帧进面板（item 337 B2 放开）：approval_requested 经面板流 upsert
 * 为交互生命周期卡（held 相位），面板头快照状态 waitingForHuman 时等待表
 * （useChildApprovals）标注升级可操作 pending——审批卡决定即回（POST approve
 * 寻址 approvalId，服务端 decide+wake 自动恢复子 run，面板无需空 resume）。
 * 文本/快照类变体仍不进面板；面板头状态 live 由父会话 SSE（subagent_running
 * v6 变体经父 reducer upsert）承担——本 hook 不重复处理快照类变体。
 *
 * 装载结果带 childSessionId 键（useSession 装载键判别同款口径）：切换/首拉未
 * 回包时渲染期判失配 → 空内容 + loading（旧面板内容不闪现，effect 内无同步
 * setState——react-hooks/set-state-in-effect 纪律）。装载为游标循环拉全快照
 * （评审 I-1：单页 200 窗截断尾部报告行——148b576 落库的 assistant 报告行
 * 必达）：nextCursor 透传续拉至空页。
 */
export function useSubagentEvents(
  client: ApiClient,
  childSessionId: string | null,
): { items: UiItem[]; loading: boolean; failed: boolean } {
  const [loaded, setLoaded] = useState<{
    sid: string;
    items: UiItem[];
    failed: boolean;
    loading: boolean;
  }>({ sid: '', items: [], failed: false, loading: false });
  useEffect(() => {
    if (!childSessionId) return;
    // 剥前缀寻址（subagent-{uuid} → {uuid}）：带前缀装载 404 实证
    const childUuid = childSessionId.replace(/^subagent-/, '');
    let alive = true;
    const controller = new AbortController();
    // ① 增量订阅（先于装载 GET——窗口期事件先缓冲，装载终态后 flush）
    const buffer: SseEvent[] = [];
    let hydrated = false;
    const applyIncrement = (ev: SseEvent) => {
      setLoaded((prev) => {
        // 键失配（切换在途）丢弃——旧订阅的迟到事件不进新面板
        if (prev.sid !== childSessionId) return prev;
        const items = upsertToolEvent(prev.items, ev);
        return items === prev.items ? prev : { ...prev, items };
      });
    };
    const bufferToUi = (): UiItem[] => {
      let items: UiItem[] = [];
      for (const ev of buffer.splice(0)) items = upsertToolEvent(items, ev);
      return items;
    };
    void (async () => {
      try {
        await client.sseFetch(`/api/sessions/${childUuid}/events/stream`, {
          signal: controller.signal,
          onEvent: (ev) => {
            // 面板取工具链 + 审批帧（item 337 B2 放开 approval_requested——子任务
            // 停靠审批时面板消息流在位呈交互卡，等待表标注后升级可操作 pending；
            // 修正前过滤器挡审批帧，「去处理」打开面板只有工具流没有审批卡）。
            // 文本/快照类变体仍不进面板（见 hook 注释裁决）
            if (
              ev.type !== 'tool_call_started' &&
              ev.type !== 'tool_call_finished' &&
              ev.type !== 'approval_requested'
            ) {
              return;
            }
            if (!hydrated) {
              buffer.push(ev);
            } else {
              applyIncrement(ev);
            }
          },
        });
      } catch {
        // 订阅失败静默：快照兜底（断连后刷新/重开面板重拉；恢复链不阻断面板）
      }
    })();
    // ② 快照装载（游标循环拉全）→ 终态后缓冲 flush + live 模式
    void (async () => {
      try {
        // 游标循环拉全（评审 I-1）：单页默认 200 条窗，子会话中长任务的工具流行
        // 轻松超窗——148b576 落库的 assistant 报告行位于事件尾部，单页快照看不到
        // 报告全文。显式 limit=200 + nextCursor 透传续拉（phase4 定稿游标链路）：
        // 尾页判定 = items.length < 200（不足页即到尾，免空页探测请求）；页数上限
        // 100（已远超子会话行数量级，纯防御服务端游标异常的死循环）。
        const PAGE_LIMIT = 200;
        const all: EventDto[] = [];
        let cursor = '';
        for (let page = 0; page < 100; page += 1) {
          const res = await client.httpFetch<Page<EventDto>>(
            `/api/sessions/${childUuid}/events?cursor=${cursor}&limit=${PAGE_LIMIT}`,
          );
          all.push(...res.items);
          const next = res.nextCursor ?? '';
          if (res.items.length < PAGE_LIMIT || next === '' || next === cursor) break;
          cursor = next;
        }
        if (!alive) return;
        // 缓冲 flush（订阅先行的窗口期增量）——增量工具卡排在回放项之后（时序即
        // 到达序）。悬挂 running 头收尾不在装载期应用（R2-I2）：收尾挂子代理快照
        // 状态前提，由 SubagentSessionPanel 渲染层按快照态派生（运行中不误标）
        const buffered = bufferToUi();
        hydrated = true;
        setLoaded({
          sid: childSessionId,
          items: [...replayToItems(all), ...buffered],
          failed: false,
          loading: false,
        });
      } catch {
        if (!alive) return;
        const buffered = bufferToUi();
        hydrated = true;
        setLoaded({ sid: childSessionId, items: buffered, failed: true, loading: false });
      }
    })();
    return () => {
      alive = false;
      controller.abort();
    };
  }, [client, childSessionId]);
  // 面板关闭态：零请求零内容
  if (!childSessionId) return { items: [], loading: false, failed: false };
  // 键失配（首拉/切换在途——装载结果属于别的子会话）：空内容 + loading 骨架
  if (loaded.sid !== childSessionId) return { items: [], loading: true, failed: false };
  return { items: loaded.items, loading: loaded.loading, failed: loaded.failed };
}

/**
 * 子会话面板事件增量 upsert（F2 + item 337 B2 审批透传）：tool_call_started 建
 * 运行卡（同 callId 已有卡——回放快照已含该调用——跳过防双卡）；tool_call_finished
 * 按 callId 更新终态（无 started 卡则直接建终态卡——快照装载期只落了 result 行的
 * 旧会话形态），交互生命周期卡同 callId 命中则按 summary 落定（与父流 reducer
 * settleInteractionFromSummary 同源——审批决定后的 resume 回执实时收口卡面）；
 * approval_requested 原位转/追加交互 held 卡（chat.tsx upsertInteractionItem
 * 单源复用——面板流与父消息流同构）。返回原数组 = 无变化（引用相等短路
 * setState）。id 用 `sub-{callId}` 前缀命名空间隔离回放卡（`t-{idx}-{callId}`）
 * ——React key 面唯一。
 */
function upsertToolEvent(items: UiItem[], ev: SseEvent): UiItem[] {
  if (ev.type === 'tool_call_started') {
    if (items.some((it) => it.kind === 'tool' && it.callId === ev.callId)) return items;
    return [
      ...items,
      {
        kind: 'tool',
        id: `sub-${ev.callId}`,
        callId: ev.callId,
        tool: ev.tool,
        status: 'running',
        summary: '',
      },
    ];
  }
  if (ev.type === 'approval_requested') {
    // 审批帧 → 交互生命周期卡（chat.tsx 单源 upsert——无卡追加 held / 命中原位转）
    return upsertInteractionItem(items, ev);
  }
  if (ev.type === 'tool_call_finished') {
    const status = ev.isError ? ('failed' as const) : ('ok' as const);
    const exists = items.some((it) => it.kind === 'tool' && it.callId === ev.callId);
    if (!exists) {
      return [
        ...items,
        {
          kind: 'tool',
          id: `sub-${ev.callId}`,
          callId: ev.callId,
          tool: ev.tool,
          status,
          summary: ev.summary,
          response: ev.response,
        },
      ];
    }
    return items.map((it) => {
      if (it.kind === 'tool' && it.callId === ev.callId) {
        return { ...it, status, summary: ev.summary, response: ev.response };
      }
      // 交互卡终局落定（B2）：审批决定后 resume 的回执实时收口（父流同源判定）
      if (it.kind === 'interaction' && it.callId === ev.callId) {
        return settleInteractionFromSummary(it, ev);
      }
      return it;
    });
  }
  return items;
}

export interface UseRunStreamResult {
  /** 发起 run：attachments 为已上传附件元数据（UploadAck 回执），空缺省兼容纯文本 run。 */
  start(prompt: string, attachments?: MessageAttachment[]): Promise<void>;
  /** steer 运行中补注（期B B3 多模态）：attachments 为已上传附件（携带 id 集随
   *  SteerRequest.attachments 下发——UploadAck.id 引用，与 RunRequest 同形态）。
   *  纯文本 steer 缺省兼容。 */
  steer(text: string, attachments?: { id: string }[]): Promise<void>;
  cancel(): void;
  /** 外部代管 run 流（本地队列自动派发流）注入显示事件：与主流同一合帧/reducer 管线 */
  pushEvent(event: SseEvent): void;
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
        setPending(normalizeApprovalRows(data?.approvals));
      } catch {
        // 恢复链失败静默（不阻断会话页；下次拉取时机自动重试）
      }
    })();
    return () => {
      alive = false;
      // StrictMode 双跑修正（评审 I1，补实现）：回滚基线——首跑结果被 alive 丢弃
      // 后第二跑以同一基线重放（否则挂载首拉永久丢失，恢复卡 dev 下永不出现；
      // prod 单跑 cleanup 仅卸载时执行，回滚无副作用）
      prevRef.current = prev;
    };
  }, [client, sessionId, runEnded]);
  return { pending, remove };
}

/**
 * 等待表 GET 回包 → 消费行归一（父会话 usePendingApprovals 与子会话
 * useChildApprovals 共用单源——callId 缺行丢弃、tool/preview 缺省兜底）。
 */
function normalizeApprovalRows(rows: unknown): PendingApprovalRow[] {
  const list = Array.isArray(rows) ? rows : [];
  return list.flatMap((raw): PendingApprovalRow[] => {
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
  });
}

/** 审批 approve 寻址的 runId 占位（零 UUID）：POST /api/runs/{run_id}/approve 的
 * 路径参数仅语义占位（服务端 `let _ = run_id` 忽略——真实寻址键是
 * body.approvalId 双寻址），只需路径形态合法（Path<Uuid>）。父会话恢复卡与
 * 子会话审批卡共用（ChatPage 恢复链同值）。 */
export const APPROVAL_RUNID_PLACEHOLDER = '00000000-0000-0000-0000-000000000000';

/**
 * 子会话审批等待表 hook（item 337 B2 轻量审批透传）：子任务停靠审批
 * （快照 status=waitingForHuman）时拉 `GET /api/sessions/{childUuid}/approvals`
 * （childSessionId 剥 subagent- 前缀寻址），面板交互卡经等待表标注升级可操作
 * pending；决定走 `POST /api/runs/{占位}/approve`（approvalId 寻址，服务端
 * decide+wake 自动恢复子 run——面板无需空 resume）。enabled=false（快照未停靠/
 * 缺席）不请求不轮询且清空本地等待表（快照翻面即收敛）。
 *
 * 拉取时机：enabled/childSessionId 变更即拉 + enabled 期 5s 轮询（子任务连续
 * 停靠多枚审批时快照 status 不翻面——轮询是新增挂起项的唯一感知通道）。
 * decide 成功（含 4101 幂等回执——run 已终态/条目已清场的过期决定）本地即行
 * 消账：卡面回落 held 相位，随 resume 的 tool_call_finished 落真实终局
 * （upsertToolEvent settle 臂）；其余错误原样抛回（卡面回退可重试）。
 */
export function useChildApprovals(
  client: ApiClient,
  childSessionId: string | null,
  enabled: boolean,
): {
  pending: PendingApprovalRow[];
  decide: (
    callId: string,
    approved: boolean,
    remember?: { tokens: string[]; scope: string },
  ) => Promise<boolean>;
  /** 本地等待表单行消账（ask 回答通道无 decide——回答成功后调用方移除） */
  remove: (callId: string) => void;
  refresh: () => void;
} {
  const [pending, setPending] = useState<PendingApprovalRow[]>([]);
  const uuid = childSessionId?.replace(/^subagent-/, '') ?? '';
  // 轮询句柄经 ref 传递（refresh 回调与 interval 共用同一 load，身份稳定）
  const loadRef = useRef<() => void>(() => {});
  useEffect(() => {
    if (!enabled || !uuid) {
      loadRef.current = () => {};
      return;
    }
    let alive = true;
    const load = () => {
      void (async () => {
        try {
          const data = await client.httpFetch<{ approvals?: unknown }>(
            `/api/sessions/${uuid}/approvals`,
          );
          if (!alive) return;
          setPending(normalizeApprovalRows(data?.approvals));
        } catch {
          // 恢复链失败静默（不阻断面板；下轮轮询自动重试）
        }
      })();
    };
    loadRef.current = load;
    load();
    const timer = setInterval(load, 5000);
    return () => {
      alive = false;
      clearInterval(timer);
      loadRef.current = () => {};
    };
  }, [client, uuid, enabled]);
  const decide = useCallback(
    async (
      callId: string,
      approved: boolean,
      remember?: { tokens: string[]; scope: string },
    ): Promise<boolean> => {
      try {
        // 请求体对齐 wire::dto::ApprovalDecision（camelCase；remember 结构化粒度
        // 同父会话交互卡口径——面板展开且有选中建议时下发）
        await client.httpFetch(`/api/runs/${APPROVAL_RUNID_PLACEHOLDER}/approve`, {
          json: remember
            ? {
                approvalId: callId,
                approved,
                rememberTokens: remember.tokens,
                rememberScope: remember.scope,
              }
            : { approvalId: callId, approved },
        });
      } catch (e: unknown) {
        // 4101 幂等回执（run 已结束/条目已清场）视同已消费；其余错误抛回
        if (e instanceof ApiError && e.envelope.code === 4101) {
          setPending((list) => list.filter((a) => a.callId !== callId));
          return true;
        }
        return false;
      }
      // 决定已落 store：本地即行消账（快照翻面/轮询兜底双保险）
      setPending((list) => list.filter((a) => a.callId !== callId));
      return true;
    },
    [client],
  );
  const remove = useCallback((callId: string) => {
    setPending((list) => list.filter((a) => a.callId !== callId));
  }, []);
  const refresh = useCallback(() => loadRef.current(), []);
  // 停靠窗外的等待表投影恒空（enabled/uuid 失效即收敛——渲染期判定免 effect
  // setState 级联；重启用后下一轮拉取整表替换，残留行不外泄）
  const visible = enabled && uuid ? pending : [];
  return { pending: visible, decide, remove, refresh };
}

/**
 * 会话事件游标循环拉尽（useSession/useSubagentEvents 装载同款分页口径的单源
 * 化——B3 续拉专用；游标语义 = 末条 ordinal，空页服务端回显请求游标）：
 * 返回 {events, cursor} 或 null（请求失败——调用方保游标原位重试）。
 */
async function exhaustEvents(
  client: ApiClient,
  sessionId: string,
  fromCursor: string,
): Promise<{ events: EventDto[]; cursor: string } | null> {
  const all: EventDto[] = [];
  let cursor = fromCursor;
  try {
    for (let page = 0; page < 100; page += 1) {
      const res = await client.httpFetch<Page<EventDto>>(
        `/api/sessions/${sessionId}/events?cursor=${cursor}&limit=200`,
      );
      all.push(...res.items);
      const next = res.nextCursor ?? '';
      if (res.items.length === 0 || next === '' || next === cursor) {
        return { events: all, cursor: next === '' ? cursor : next };
      }
      cursor = next;
    }
    return { events: all, cursor };
  } catch {
    return null;
  }
}

/** B3 续拉轮询周期（活跃期低频——notice 轮秒级时延感知即达标）。 */
const TAIL_POLL_MS = 5000;
/** 活跃归零后的续拉宽限窗：子任务终态先落（快照翻已结束）、Queued 臂 notice 轮
 * 后到（同会话串行队列稍后执行）——归零即刻退订会漏收通知轮，宽限窗覆盖之。 */
const TAIL_GRACE_MS = 90_000;

/**
 * 活跃期父会话事件游标续拉（item 337 B3——空闲期通道落地）：
 *
 * 父 run 结束后页面无任何长连通道，子任务完成触发的 Queued 臂 notice 轮
 * （通知 user 行 + 确认正文，落库不经 bus）对 UI 完全不可见，直到手动刷新。
 * 本 hook 在「有非终态子代理（含停靠审批/停靠待命）或 90s 宽限窗内」且「页面
 * 空闲（无本地订阅的 run 在途）」时，周期 `GET /api/sessions/{id}/events?
 * cursor=<尾游标>` 续拉增量行，经 replayToItems 重放后 items_merge 合并主流
 * ——notice 轮实时补进对话，游标推进不重不漏。每 tick 顺带 onTick 回调
 * （宿主页刷新子代理快照——停靠状态不经 session_events，独立感知通道）。
 *
 * 无重复不变式（游标恒指向「已渲染面之后」）：
 * - 基线（首次 engaged+idle tick）：从 '' 拉尽全量并合并——id 寻址
 *   （items_merge）对既有回放项是同值幂等替换，只追加装载后的新行；
 * - 本地 run 在途（idle=false）：暂停拉取；run 结束沿（false→true）置 rebase
 *   ——该 run 的落库行已经主流 SSE 实时渲染，游标快进越过（重放会与实时内容
 *   重复）。已知窗口（登记）：上次 tick 到 run 启动之间落库的行随 rebase 跳过
 *   （≤1 个轮询周期；行为同旧版「刷新前不可见」，不劣化）。
 * - 会话切换：游标/尾部缓冲归零重建立。
 */
export function useSessionEventTail(
  client: ApiClient,
  sessionId: string,
  opts: {
    /** 子代理能力位（未装配域零请求） */
    enabled: boolean;
    /** 非终态子代理数（含 waitingForHuman/parked——pill 活跃同口径） */
    activeCount: number;
    /** 页面空闲（无本地订阅的 run 在途——ChatPage 传 !state.running，队列轮
     *  经 pushEvent 的 run_started 同样翻面） */
    idle: boolean;
    /** 每 tick 旁路回调（宿主页刷新子代理快照） */
    onTick?: () => void;
  },
): void {
  const dispatch = useChatDispatch();
  const optsRef = useRef(opts);
  useLayoutEffect(() => {
    optsRef.current = opts;
  });
  // 游标态（会话键 ref 内聚——切换/重建立见 effect）
  const cursorRef = useRef<string | null>(null);
  const tailRef = useRef<EventDto[]>([]);
  const rebaseRef = useRef(false);
  const inflightRef = useRef(false);
  const idleRef = useRef(opts.idle);
  // 活跃沿时刻（0=从未活跃）：计数任何变化（含 →终态收敛）刷新——宽限窗锚点
  const activeCountRef = useRef(opts.activeCount);
  const lastActiveAtRef = useRef(0);

  const tick = useCallback(async () => {
    const o = optsRef.current;
    if (!o.enabled || inflightRef.current) return;
    const engaged =
      activeCountRef.current > 0 ||
      (lastActiveAtRef.current > 0 && Date.now() - lastActiveAtRef.current < TAIL_GRACE_MS);
    if (!engaged || !idleRef.current) return;
    inflightRef.current = true;
    try {
      o.onTick?.();
      // rebase（本地 run 结束沿 / 游标未建立）：游标快进到当前尾部。
      // 基线不缓存事件（tailRef 保持空起步）——全量重放只此一次且 id 幂等，
      // 其后尾部增量缓冲恒小（跨 tick 工具配对仍全量重放该缓冲）
      if (rebaseRef.current || cursorRef.current === null) {
        const end = await exhaustEvents(client, sessionId, '');
        if (end !== null) {
          cursorRef.current = end.cursor;
          tailRef.current = [];
          rebaseRef.current = false;
        }
        return;
      }
      const end = await exhaustEvents(client, sessionId, cursorRef.current);
      if (end === null) return; // 失败保游标原位（下 tick 重试，无重复风险）
      cursorRef.current = end.cursor;
      if (end.events.length === 0) return;
      tailRef.current.push(...end.events);
      dispatch({ type: 'items_merge', items: replayToItems(tailRef.current) });
    } finally {
      inflightRef.current = false;
    }
  }, [client, sessionId, dispatch]);

  // 轮询循环：首 tick 600ms 后（活跃窗快速接管），此后固定周期
  useEffect(() => {
    if (!opts.enabled) return;
    const kick = setTimeout(() => void tick(), 600);
    const timer = setInterval(() => void tick(), TAIL_POLL_MS);
    return () => {
      clearTimeout(kick);
      clearInterval(timer);
    };
  }, [opts.enabled, tick]);

  // 活跃计数沿：任何变化刷新宽限窗锚点
  useEffect(() => {
    if (activeCountRef.current !== opts.activeCount) {
      activeCountRef.current = opts.activeCount;
      lastActiveAtRef.current = Date.now();
    }
  }, [opts.activeCount]);
  // 挂载计数>0（刷新态直达活跃窗）：宽限窗立即生效
  useEffect(() => {
    if (opts.activeCount > 0) lastActiveAtRef.current = Date.now();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅挂载沿
  }, []);
  // idle 沿：run 结束（false→true）置 rebase（快进越过本 run 落库行——它们已由
  // 主流 SSE 实时渲染）；run 开始沿不动（若已有待 rebase 保持——启动前间隙行
  // 一并快进）
  useEffect(() => {
    const prev = idleRef.current;
    idleRef.current = opts.idle;
    if (!prev && opts.idle) rebaseRef.current = true;
  }, [opts.idle]);
  // 会话切换：游标态归零（重建立基线）
  useEffect(() => {
    cursorRef.current = null;
    tailRef.current = [];
    rebaseRef.current = false;
  }, [client, sessionId]);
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

/**
 * 增量段（合帧缓冲的有序单元）：帧内按**到达顺序**排列，相邻同类增量合并。
 * 正文与思考必须保序派发——思考的最后一截与正文的开头常常同一个网络包到达
 * （思考 → 正文切换处的常态，真实 SSE 抓包实证），分桶合并再「先正文后思考」
 * 派发会把到达序改成「正文头 → 思考尾巴」，reducer 据此把一句话劈成「正文头 /
 * 思考行 / 正文尾」三行（用户实测「实时渲染没有整合感」根因；落库行同一步只有
 * 一个思考块 + 一段完整正文——刷新回放即合并，实时与回放不同形）。
 */
interface DeltaSeg {
  type: 'text_delta' | 'thinking_delta';
  delta: string;
}

/** 增量缓冲与合帧取消句柄（主流与恢复流各自持有，跨流隔离防残留拼接）。 */
interface RunEventDeps {
  buffer: DeltaSeg[];
  cancelFlushRef: { current: (() => void) | null };
  flush: () => void;
  onFinished?: () => void;
}

/** 按到达顺序派发缓冲的增量段（相邻同类已合并），派发后清空缓冲。 */
function dispatchDeltaSegs(dispatch: Dispatch<ChatAction>, buffer: DeltaSeg[]): void {
  for (const seg of buffer.splice(0)) {
    dispatch({ type: 'apply', event: { type: seg.type, delta: seg.delta } as SseEvent });
  }
}

/**
 * run 流事件处理（POST /run 主流与 GET run/stream 恢复流共用）：增量事件入缓冲等
 * rAF 合帧；非增量事件先冲刷缓冲保证顺序再直接派发；终态事件回调 onFinished。
 */
function handleRunEvent(dispatch: Dispatch<ChatAction>, event: SseEvent, deps: RunEventDeps): void {
  if (event.type === 'text_delta' || event.type === 'thinking_delta') {
    // 空增量不入缓冲（空段派发等价于无操作，还会误占「有待冲刷增量」判定）
    if (event.delta) {
      const last = deps.buffer[deps.buffer.length - 1];
      if (last && last.type === event.type) last.delta += event.delta;
      else deps.buffer.push({ type: event.type, delta: event.delta });
    }
  } else {
    // 非增量事件先冲刷缓冲保证顺序，再直接派发；cancel 后必须把引用置回
    // null，否则后续 `!cancelFlushRef.current` 恒 false，delta 不再被合帧调度
    if (deps.cancelFlushRef.current) {
      deps.cancelFlushRef.current();
      deps.cancelFlushRef.current = null;
    }
    deps.flush();
    dispatch({ type: 'apply', event });
    if (
      event.type === 'run_finished' ||
      event.type === 'run_error' ||
      event.type === 'run_interrupted'
    ) {
      deps.onFinished?.();
    }
    return;
  }
  if (!deps.cancelFlushRef.current) {
    deps.cancelFlushRef.current = scheduleFlush(() => {
      deps.cancelFlushRef.current = null;
      deps.flush();
    });
  }
}

export function useRunStream(
  client: ApiClient,
  sessionId: string,
  opts: {
    onFinished?: () => void;
    /** 普通 run 主流生命周期旁路（队列管理器跟踪运行占用/终态，不代它派发显示） */
    onLifecycleEvent?: (event: SseEvent) => void;
  } = {},
): UseRunStreamResult {
  const dispatch = useChatDispatch();
  const bufferRef = useRef<DeltaSeg[]>([]);
  const cancelFlushRef = useRef<(() => void) | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  // opts 回调经 ref 读取（layout effect 同步，保证回调最新且 start 身份稳定不随内联对象重建）
  const optsRef = useRef(opts);
  useLayoutEffect(() => {
    optsRef.current = opts;
  });
  // 会话身份哨兵（串台根修②）：hook 最新 sessionId——在途流的事件回调据此判别
  // 「流归属会话 ≠ 当前会话」（用户已切走）丢弃迟到派发。layout effect 同步于
  // 提交更新（SSE 回调是独立任务，永远读不到「已提交未更新」的中间态——passive
  // effect 更新会留窗口）。渲染期直写 ref 违 react-hooks/refs，故走 effect
  const activeSidRef = useRef(sessionId);
  useLayoutEffect(() => {
    activeSidRef.current = sessionId;
  }, [sessionId]);

  // 切换即清理（串台根修①）：/sessions/:id 切换会话复用同一 ChatPage 实例
  //（路由参数变更不卸载）——清理若只挂卸载，在途 run 流便持续向已切走的页面
  // 派发事件（旧会话 SSE 增量渲染进新会话——串台）。挂 sessionId 依赖：切换/
  // 卸载都中止在途流 + 取消挂起合帧帧 + 清空增量缓冲。run 服务端继续执行不受理
  // 断（对齐刷新恢复链语义：流断 ≠ run 停），返回旧会话经回放 + run/stream
  // 恢复订阅重建实时视图
  useEffect(() => {
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
      if (cancelFlushRef.current) {
        cancelFlushRef.current();
        cancelFlushRef.current = null;
      }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- bufferRef 是增量缓冲非渲染节点：清理期取当下值清零（切走后残留增量不可达——挂起帧已取消且 start 起手再清零）正是本意
      bufferRef.current.splice(0);
    };
  }, [sessionId]);

  const flush = useCallback(() => {
    dispatchDeltaSegs(dispatch, bufferRef.current);
  }, [dispatch]);

  const start = useCallback(
    async (prompt: string, attachments?: MessageAttachment[]) => {
      // 跨 run 隔离：清零上一 run 可能残留的增量缓冲，并取消其挂起的合帧帧
      //（流异常中断时 buffer 不经 flush，直接复用会把残留拼进本次 run 的消息）
      if (cancelFlushRef.current) {
        cancelFlushRef.current();
        cancelFlushRef.current = null;
      }
      bufferRef.current.splice(0);
      const controller = new AbortController();
      abortRef.current = controller;
      // 空文本 run = 审批回填后的 resume（框架 RESUME HELD CALLS 语义：空 user turn
      // 不入历史、恢复已决的挂起调用）——不产 optimistic 气泡，避免 UI 出现空消息
      if (prompt.length > 0) {
        dispatch({
          type: 'optimistic_user',
          text: prompt,
          attachments: attachments?.length ? attachments : undefined,
        });
      }
      // 附件 id 列表（UploadAck.id 引用，对齐 wire::dto::RunRequest.attachments）：
      // 无附件时省略 attachments 键——serde(default) 兼容缺省，且请求体与无附件
      // 历史形态完全一致（装配测试逐字段断言不破）
      const attachmentIds = (attachments ?? []).map((a) => a.id);
      const json =
        attachmentIds.length > 0
          ? { messages: [{ role: 'user', text: prompt }], attachments: attachmentIds }
          : { messages: [{ role: 'user', text: prompt }] };
      await client.sseFetch(`/api/sessions/${sessionId}/run`, {
        // 请求体对齐 wire::dto::RunRequest：messages 数组（RunMessage{role,text}），无 prompt 字段
        json,
        signal: controller.signal,
        onEvent: (event: SseEvent) => {
          // 迟到事件哨兵（串台根修②）：闭包 sessionId = 流归属会话（start 即此
          // 会话的 run），≠ 哨兵（当前会话）= 用户已切走——事件丢弃不派发。覆盖
          // ①切换提交到清理生效之间的到达事件（切换中止已封死主流窗口，此为同帧
          // 兜底）；②切换后经异步链启动的过期流（审批回填 → run.start('') resume
          // ——POST 仍照常发出，服务端决定消费不受影响，仅显示事件不入新会话视图）
          if (activeSidRef.current !== sessionId) return;
          optsRef.current.onLifecycleEvent?.(event);
          handleRunEvent(dispatch, event, {
            buffer: bufferRef.current,
            cancelFlushRef,
            flush,
            onFinished: () => optsRef.current.onFinished?.(),
          });
        },
      });
    },
    [client, sessionId, dispatch, flush],
  );

  const steer = useCallback(
    async (text: string, attachments?: { id: string }[]) => {
      // 请求体对齐 wire::dto::SteerRequest（phase3 定稿载荷字段为 content；期B B3
      // 加字段 attachments=UploadAck.id 引用——加字段非破坏，旧后端忽略）
      await client.httpFetch(`/api/sessions/${sessionId}/steer`, {
        json: { content: text, attachments: (attachments ?? []).map((a) => a.id) },
      });
    },
    [client, sessionId],
  );

  const cancel = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    // 本地打断兜底（审计 P2）：abort 后后端补发的 outcome_unknown 回执/
    // run_interrupted 因流断开丢失——本地立即落 aborted 终态（running 卡不再
    // 假活动到刷新；参照 cancelRun 同款兜底）
    dispatch({ type: 'cancel_local' });
    void client.httpFetch(`/api/sessions/${sessionId}/cancel`, { json: {} });
  }, [client, sessionId, dispatch]);

  const pushEvent = useCallback(
    (event: SseEvent) => {
      handleRunEvent(dispatch, event, {
        buffer: bufferRef.current,
        cancelFlushRef,
        flush,
        onFinished: () => optsRef.current.onFinished?.(),
      });
    },
    [dispatch, flush],
  );

  return { start, steer, cancel, pushEvent };
}

/**
 * 活跃 run 刷新恢复订阅（脱管终结）：POST /run 的 SSE 流是唯一增量源，run 执行中
 * 刷新页面即流中断——text_delta 等增量永久丢失，模型回复只在下一轮回放才可见。
 * 恢复链：回放装载完成（enabled = state.loaded，防 reset 清掉恢复态/流事件）→
 * GET /api/sessions/{id}/run 查运行态 → running 时 dispatch run_started 恢复
 * "运行中"UI（Composer 打断/插入指示）+ 挂 GET /api/sessions/{id}/run/stream
 * （与 POST /run 同一 bus 回流通道，GET 版 Authorization 头）→ 事件按既有 reducer
 * 分发（handleRunEvent 与主流共用）→ 终态帧关流回 idle。
 *
 * 边界登记：bus 即时通道不缓存历史——刷新前已损失的 text_delta 不追溯（增量从挂流
 * 时刻起续），轮末整轮 message 行落库回放兜底（下次重进看到完整文本）。
 * enabled=loaded 的时序保证回放 reset 先于流事件（防 reset 清流增量）；查询与挂流
 * 之间 run 结束的竞态窗由服务端兜底（stream 端点订阅后复查注册表，无活跃 run 立即
 * EOF）。查询/挂流失败静默——恢复链是增量通道，回放兜底不阻断会话页。
 */
export function useRunRestore(
  client: ApiClient,
  sessionId: string,
  enabled: boolean,
  opts?: {
    onLifecycleEvent?: (event: SseEvent) => void;
    /** 挂流前实时判定是否已有队列管理器自有流在代管显示（防双通道重复增量） */
    shouldSkipStream?: () => boolean;
  },
): void {
  const dispatch = useChatDispatch();
  const bufferRef = useRef<DeltaSeg[]>([]);
  const cancelFlushRef = useRef<(() => void) | null>(null);
  const optsRef = useRef(opts);
  useLayoutEffect(() => {
    optsRef.current = opts;
  });

  const flush = useCallback(() => {
    dispatchDeltaSegs(dispatch, bufferRef.current);
  }, [dispatch]);

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    let alive = true;
    void (async () => {
      let status: { running: boolean; runId?: string };
      try {
        status = await client.httpFetch<{ running: boolean; runId?: string }>(
          `/api/sessions/${sessionId}/run`,
        );
      } catch {
        return; // 运行态查询失败静默（不挂流，回放兜底）
      }
      if (!alive || !status?.running) return;
      // 队列注册表自有队列流已在代管该会话实时显示与运行态——跳过重复恢复挂流
      if (optsRef.current?.shouldSkipStream?.()) return;
      // 恢复"运行中"UI 态：run_started 不再由服务端重发（bus 不重放历史），本地补
      // 状态机——runId 缺失时置空串（activeRunId 仅作展示关联，审批寻址走 callId）
      const startedEv = { type: 'run_started', runId: status.runId ?? '' } as SseEvent;
      optsRef.current?.onLifecycleEvent?.(startedEv);
      dispatch({
        type: 'apply',
        event: startedEv,
      });
      try {
        await client.sseFetch(`/api/sessions/${sessionId}/run/stream`, {
          signal: controller.signal,
          onEvent: (event: SseEvent) => {
            if (!alive) return;
            optsRef.current?.onLifecycleEvent?.(event);
            handleRunEvent(dispatch, event, {
              buffer: bufferRef.current,
              cancelFlushRef,
              flush,
            });
          },
        });
      } catch {
        // 恢复流失败静默：竞态 EOF 走正常结束路径不抛错，网络故障靠回放兜底
      }
    })();
    return () => {
      alive = false;
      controller.abort();
      // 取消挂起的合帧帧（帧回调在 effect 生命周期外不应再触发 dispatch）
      if (cancelFlushRef.current) {
        cancelFlushRef.current();
        cancelFlushRef.current = null;
      }
    };
  }, [client, sessionId, enabled, dispatch, flush]);
}
