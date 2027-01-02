import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { Link, useParams, useSearchParams, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import { ApiError } from '@/api/client';
import { msg } from '@/feedback';
import type {
  GoalSnapshot,
  ModelDto,
  Page,
  ProviderDto,
  SseEvent,
  SubagentSnapshot,
} from '@/api/types';
import { EMPTY_SETTINGS } from '@/utils/sessionSettings';
import {
  APPROVAL_RUNID_PLACEHOLDER,
  useGoalSnapshot,
  usePendingApprovals,
  useRunRestore,
  useRunStream,
  useSession,
  useSessionEventTail,
  useSubagentSnapshots,
} from '@/api/hooks';
import {
  CAPABILITY_GOAL,
  CAPABILITY_SUBAGENT,
  hasCapability,
  useCapabilities,
} from '@/capabilities';
import { ChatProvider, useChatState, useChatDispatch, type MessageAttachment } from '@/state/chat';
import { getSteerQueueRegistry, type ForegroundSink } from '@/state/steerQueue';
import { MessageList, type TurnJump } from '@/components/MessageList';
import { Composer } from '@/components/Composer';
import { TurnNav, type TurnEntry } from '@/components/TurnNav';
import { BoardNoticeBar } from '@/components/BoardNoticeBar';
import { GoalCard } from '@/components/GoalCard';
import { SubagentActivityPill } from '@/components/SubagentActivityPill';
import { SubagentSessionPanel } from '@/components/SubagentSessionPanel';
import { withInteractionPending } from '@/utils/interaction';
import { parseSubagentNotice, noticeStatsOf } from '@/utils/subagentNotice';
import { isTerminalSubagentStatus } from '@/utils/subagentRows';
import { splitBoardInjected } from '@/utils/boardDigest';
import {
  ASK_USER_TOOL,
  resetAskInteractionMemo,
  type RememberRequest,
} from '@/components/InteractionCard';
import { resetToolExpandMemo } from '@/components/ToolCard';
import { resetToolGroupExpandMemo } from '@/components/ToolCallGroup';
import { resetReasoningExpandMemo } from '@/components/ReasoningRow';
import { SessionTitle } from '@/components/SessionTitle';
import { SessionAttachmentsDrawer } from '@/components/SessionAttachmentsDrawer';
import { Icon, ICON_FILE_TEXT, ICON_HAND } from '@/components/icons';

// 分屏面板宽度钳制（分隔带可拖拽调宽批）：右栏占比 30%~60%——下限保父会话
// 消息流可用（分屏是辅助视角），上限保左栏可读
const SPLIT_RATIO_MIN = 30;
const SPLIT_RATIO_MAX = 60;
const SPLIT_RATIO_DEFAULT = 42;
const SPLIT_RATIO_KEY = 'adk-split-ratio';

function clampSplitRatio(v: number): number {
  if (!Number.isFinite(v)) return SPLIT_RATIO_DEFAULT;
  return Math.min(SPLIT_RATIO_MAX, Math.max(SPLIT_RATIO_MIN, Math.round(v)));
}

function readSplitRatio(): number {
  try {
    const raw = localStorage.getItem(SPLIT_RATIO_KEY);
    if (!raw) return SPLIT_RATIO_DEFAULT;
    return clampSplitRatio(Number(raw));
  } catch {
    return SPLIT_RATIO_DEFAULT;
  }
}

/**
 * steer 注入轻提示：挂载 3 秒后自动消账（key=note id——同轮多次 steer 各自计时）。
 * 提示文案固定（后端 note 为 "steer {id} 已注入" 内部形态，不直出）。
 * onDone 须传稳定引用（dispatch 包装 useCallback），否则计时被重渲染反复重置。
 */
function SteerNotice(props: { onDone: () => void }) {
  const { onDone } = props;
  useEffect(() => {
    const timer = setTimeout(onDone, 3000);
    return () => clearTimeout(timer);
  }, [onDone]);
  return (
    <div
      className="mx-4 mb-1 rounded-[var(--radius-sm)] bg-[var(--accent-dim)] px-3 py-1.5 text-xs text-[var(--accent-secondary)]"
      data-testid="steer-notice"
    >
      已加入当前轮（steer）——模型将在本轮剩余推理中使用
    </div>
  );
}

/**
 * 恢复卡 approve 寻址的 runId 占位：零 UUID 常量单源在 api/hooks
 * （APPROVAL_RUNID_PLACEHOLDER——路径参数服务端忽略，真实寻址键是
 * body.approvalId；item 337 起子会话审批卡共用同值）。
 */
const RESTORE_RUN_PLACEHOLDER = APPROVAL_RUNID_PLACEHOLDER;

export function ChatPage() {
  const { id } = useParams();
  const sessionId = id ?? '';
  return (
    <ChatProvider>
      <ChatInner sessionId={sessionId} />
    </ChatProvider>
  );
}

/** 拖拽载荷是否带文件（参照 yIn / ken：types 含 Files，或 items 里有 file 项
 *  ——后者是部分浏览器拖文件时 types 不带 Files 的兜底判据）。 */
function hasFilePayload(dt: DataTransfer | null): boolean {
  if (!dt) return false;
  if (Array.from(dt.types ?? []).includes('Files')) return true;
  return Array.from(dt.items ?? []).some((item) => item.kind === 'file');
}

function ChatInner(props: { sessionId: string }) {
  const client = useApi();
  const { session, reload: reloadSession } = useSession(client, props.sessionId);
  const navigate = useNavigate();
  const state = useChatState();
  const dispatch = useChatDispatch();
  const [approvalBusy, setApprovalBusy] = useState(false);
  const [resumeBusy, setResumeBusy] = useState(false);
  // 会话附件抽屉（item 316 G7 F-4）：顶栏「附件」按钮 + Drawer；refreshSeq 在
  // artifact_created / run_finished 到达时递增，抽屉开启时重拉第一页
  const [attachmentsOpen, setAttachmentsOpen] = useState(false);
  const [attachmentsRefreshSeq, setAttachmentsRefreshSeq] = useState(0);
  // steer 提示消账稳定引用（SteerNotice 计时器依赖）
  const dismissSteerNote = useCallback(() => dispatch({ type: 'steer_note_dismiss' }), [dispatch]);
  // ── 拖拽文件入会话（对齐参照实现 Z2）──
  // dragover 持续刷新 300ms 兜底定时（拖拽停顿/离开窗口即自动收遮罩，子元素间
  // 穿越 dragleave 抖动免疫）；drop/dragend 立即落文件入 composer 草稿链路。
  const [dragActive, setDragActive] = useState(false);
  const [dropPayload, setDropPayload] = useState<{ files: File[]; seq: number } | null>(null);
  const dragTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const dropSeqRef = useRef(0);
  const clearDragTimer = useCallback(() => {
    if (dragTimerRef.current) {
      clearTimeout(dragTimerRef.current);
      dragTimerRef.current = null;
    }
  }, []);
  const armDragFallback = useCallback(() => {
    clearDragTimer();
    dragTimerRef.current = setTimeout(() => setDragActive(false), 300);
  }, [clearDragTimer]);
  useEffect(
    () => () => {
      if (dragTimerRef.current) clearTimeout(dragTimerRef.current);
    },
    [],
  );
  const onDragOver = (e: React.DragEvent) => {
    if (!hasFilePayload(e.dataTransfer)) return;
    e.preventDefault();
    // dropEffect=copy（参照 v4 附件区 dragover）：只加附件，不触发浏览器默认的
    // 导航/打开文件
    e.dataTransfer.dropEffect = 'copy';
    setDragActive(true);
    armDragFallback();
  };
  // 容器 dragleave（参照 onDragLeave：进入的元素仍在容器内不收）：子元素间穿越
  // 不收遮罩；离开容器（relatedTarget 在容器外 / 离开窗口为 null）立即收——
  // 不等 300ms 兜底定时
  const onDragLeave = (e: React.DragEvent) => {
    const next = e.relatedTarget;
    if (next instanceof Node && e.currentTarget.contains(next)) return;
    clearDragTimer();
    setDragActive(false);
  };
  // 窗口失焦收遮罩（参照 window blur 监听）：拖拽中切走窗口 / 弹出系统对话框，
  // 不再有 dragover 也不一定有 dragleave
  useEffect(() => {
    const hide = () => {
      clearDragTimer();
      setDragActive(false);
    };
    window.addEventListener('blur', hide);
    return () => window.removeEventListener('blur', hide);
  }, [clearDragTimer]);
  const onDrop = (e: React.DragEvent) => {
    e.preventDefault();
    clearDragTimer();
    setDragActive(false);
    const files = Array.from(e.dataTransfer.files ?? []);
    if (files.length === 0) return;
    dropSeqRef.current += 1;
    setDropPayload({ files, seq: dropSeqRef.current });
  };
  const queueRegistry = useMemo(() => getSteerQueueRegistry(client), [client]);
  const subscribeQueue = useCallback(
    (cb: () => void) => queueRegistry.subscribe(cb),
    [queueRegistry],
  );
  // 队列按 sessionId 键隔离订阅：切会话首帧即只读当前会话队列（不闪旧会话队列）
  const steerQueue = useSyncExternalStore(subscribeQueue, () =>
    queueRegistry.getQueue(props.sessionId),
  );
  const queuePaused = useSyncExternalStore(subscribeQueue, () =>
    queueRegistry.isQueuePaused(props.sessionId),
  );
  // 会话附件抽屉刷新信号（item 316 G7 F-4）：artifact_created（新产物落库）或
  // run 结束（run_finished）到达时递增——抽屉开启时重拉第一页（不新增 SSE 事件）。
  // 评审 F-1：主通道（useRunStream / useRunRestore 的 onLifecycleEvent）与队列通道
  // （steerQueue 经 queueSink.pushEvent → useRunStream.pushEvent，只走 handleRunEvent
  // 不回调 onLifecycleEvent）两路事件都须触达，故抽公共 helper 两处同调。
  const bumpAttachmentsRefresh = useCallback((ev: SseEvent) => {
    if (ev.type === 'artifact_created' || ev.type === 'run_finished') {
      setAttachmentsRefreshSeq((v) => v + 1);
    }
  }, []);
  const onRunLifecycle = useCallback(
    (ev: SseEvent) => {
      queueRegistry.handleStreamEvent(props.sessionId, ev);
      bumpAttachmentsRefresh(ev);
    },
    [queueRegistry, props.sessionId, bumpAttachmentsRefresh],
  );
  const run = useRunStream(client, props.sessionId, { onLifecycleEvent: onRunLifecycle });
  // ask 草稿记忆生产清空入口（评审 M-2：模块级 Map 增长收口）——cleanup 承载
  // 会话切换（sessionId 变更先卸后挂）与页面卸载两时机；pending 期卸载且永不
  // 落定的草稿条目不再跨会话累积（StrictMode 双挂载清空空 Map 无副作用）。
  // 工具卡/折叠组展开态记忆同款收口（P1 审计 #3）：跨会话不残留旧展开态
  useEffect(() => {
    return () => {
      resetAskInteractionMemo();
      resetToolExpandMemo();
      resetToolGroupExpandMemo();
      resetReasoningExpandMemo();
    };
  }, [props.sessionId]);
  // goal 状态卡（Task 10）：health capabilities 无 goal 能力位（未启用/装配降级）
  // 不挂载不回读；装载走 GET 回读，实时刷新走 SSE GoalUpdated（reducer）
  const goalEnabled = hasCapability(useCapabilities(), CAPABILITY_GOAL);
  useGoalSnapshot(client, props.sessionId, goalEnabled);
  // 子代理状态卡（subagent P3 Task 6）：同 goal 口径——能力位门控挂载与回读；
  // runEnded 补拉臂（G1）：主回合结束（含竞态丢帧形态）回读事实源，pill 立即
  // 在位/刷新（hook 注释载明接法与 P2 预留面）
  const subagentsEnabled = hasCapability(useCapabilities(), CAPABILITY_SUBAGENT);
  const { refresh: refreshSubagents } = useSubagentSnapshots(
    client,
    props.sessionId,
    subagentsEnabled,
    !state.running,
  );
  // notice 到达自动刷新（steer_accepted 消费）：Steered 臂回报注入父活跃轮后
  // 框架步边界消费即发 SteerAccepted → steerNote 置位——此刻补拉子代理快照
  // （launches+adk_runs 事实源），pill 即收敛服务端事实（完成子代理翻「已结束」）。
  // 用户手动 steer 同帧同语义，同值幂等 GET 无害。
  useEffect(() => {
    if (state.steerNote) refreshSubagents();
  }, [state.steerNote, refreshSubagents]);

  // ── B3 活跃期游标续拉（item 337）：空闲期通道——子任务非终态（含停靠审批/
  // 停靠待命）或 90s 宽限窗内，父会话 events 游标续拉把 Queued 臂 notice 轮
  // （通知行+正文，落库不经 bus）实时补进对话；每 tick 顺带刷新快照（waitingForHuman
  // 停靠不经 session_events——快照刷新是「去处理」入口翻面的感知通道）。
  // idle = !state.running（本地订阅面无在途 run——队列轮经 pushEvent 的
  // run_started 同样翻面；运行窗行由主流 SSE 实时渲染，hook 内 rebase 快进防重复）
  const subagentActiveCount = useMemo(
    () =>
      Object.values(state.subagents).filter((s) => !isTerminalSubagentStatus(s.status)).length,
    [state.subagents],
  );
  useSessionEventTail(client, props.sessionId, {
    enabled: subagentsEnabled,
    activeCount: subagentActiveCount,
    idle: !state.running,
    onTick: refreshSubagents,
  });

  // ── 子代理分屏态（分屏交互批，用户裁定：对齐参照实现分屏形态——撤跳页/新标签）──
  // URL query 承载分屏态（?child=<快照 sessionId>）：刷新保持、关闭移除、多子代理
  // 切换即换面板（useSearchParams 函数式更新保留其它 param）。
  const [searchParams, setSearchParams] = useSearchParams();
  const childSessionId = searchParams.get('child');
  // 点工具流入口 → 写 ?child=（快照 sessionId 原样入 URL——subagent- 前缀由面板
  // hook 内剥除寻址 http-api）
  const openSubagentPanel = useCallback(
    (snap: SubagentSnapshot) => {
      setSearchParams((prev) => {
        const next = new URLSearchParams(prev);
        next.set('child', snap.sessionId);
        return next;
      });
    },
    [setSearchParams],
  );
  // 面板关闭钮 → 移除 ?child= 回单栏（左栏 flex-1 自动回满宽）
  const closeSubagentPanel = useCallback(() => {
    setSearchParams((prev) => {
      const next = new URLSearchParams(prev);
      next.delete('child');
      return next;
    });
  }, [setSearchParams]);
  // 面板头快照：GET 回读/SSE upsert 的快照表按 sessionId 查（刷新态回读未完成时
  // null——面板头兜底名，快照装载后名称/状态/图标自动就位）
  const childSnapshot = useMemo<SubagentSnapshot | null>(
    () =>
      childSessionId
        ? (Object.values(state.subagents).find((s) => s.sessionId === childSessionId) ?? null)
        : null,
    [childSessionId, state.subagents],
  );

  // ── 分屏分隔带可拖拽调宽（追加批）：右栏占比 state（localStorage 持久化——
  // 刷新保持），分隔带手柄 pointer 拖拽实时改比、松手落盘。pointer capture 挂
  // 手柄元素（拖出手柄范围事件持续派发）；宽度比例钳制 30%~60%（clampSplitRatio）。
  // 触屏不覆盖（pointer events 桌面鼠标为主——登记即可）
  const [splitRatio, setSplitRatio] = useState<number>(() => readSplitRatio());
  const [resizing, setResizing] = useState(false);
  const splitWrapRef = useRef<HTMLDivElement>(null);
  const onResizeStart = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault();
    // 可选链调用（jsdom 无 setPointerCapture——真机浏览器恒有；缺捕获时事件
    // 处理器仍挂手柄本身，小范围拖拽可用，不阻断 resizing 置位）
    e.currentTarget.setPointerCapture?.(e.pointerId);
    setResizing(true);
  }, []);
  const onResizeMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (!resizing) return;
      const rect = splitWrapRef.current?.getBoundingClientRect();
      if (!rect || rect.width <= 0) return;
      // 手柄 x → 右栏占比：容器右缘到手柄的水平距离 / 容器宽
      setSplitRatio(clampSplitRatio(((rect.right - e.clientX) / rect.width) * 100));
    },
    [resizing],
  );
  const onResizeEnd = useCallback(() => {
    setResizing(false);
    // 松手落盘：闭包 splitRatio 经依赖链保持最新（move 中 setSplitRatio 触发
    // 重渲染 → onResizeEnd 重建 → 松手时刻的 ratio 已在闭包内）
    try {
      localStorage.setItem(SPLIT_RATIO_KEY, String(splitRatio));
    } catch {
      // 持久化失败静默（隐私模式等——比例仅本会话生效，功能不受损）
    }
  }, [splitRatio]);

  // ── 子代理快照全集（胶囊组重构批）：快照表值集投影（GET 回读 + SSE 四变体
  // 实时 upsert）——activity 胶囊统计与行列表数据源；活跃集派生（cancel 链
  // 沿用）+ 逐个停止回调（POST cancel 落账回包 upsert——空闲会话页无 SSE 通道
  // 时的唯一即时刷新路径，与 SSE 推送同值幂等；失败静默，钮恢复可重试，服务端
  // 状态以 SSE/GET 兜底）
  const subagentList = useMemo(() => Object.values(state.subagents), [state.subagents]);
  const onCancelSubagent = useCallback(
    (snap: SubagentSnapshot) =>
      client
        .httpFetch<SubagentSnapshot>(
          `/api/sessions/${props.sessionId}/subagents/${encodeURIComponent(snap.id)}/cancel`,
          { method: 'POST' },
        )
        .then((fresh) => dispatch({ type: 'subagent_upsert', subagent: fresh }))
        .catch(() => {
          // 失败静默（服务端事实源为准，SSE/GET 兜底）——列表面板钮恢复可重试
        }),
    [client, props.sessionId, dispatch],
  );

  // ── 子代理流尾插槽退役（胶囊组重构批）：消息流独立卡（SubagentNoticeCard/
  // SubagentCard）全面退役——父会话消息流子代理呈现 = 纯胶囊组（composer 上沿
  // goal+activity 并排；用户裁定收起默认），通知行聚合为胶囊计数源（noticeStats
  // 兜底位）。MessageList footer 插槽 API 保留（无内容不传）

  // 审批等待态服务端恢复（架构断点修复）：pendingApproval 是 SSE 内存态，刷新即丢
  // ——等待表 GET 重建交互卡（挂载/会话切换/run 结束后拉取，见 hook 注释）
  const { pending: restoredApprovals, remove: removeRestored } = usePendingApprovals(
    client,
    props.sessionId,
    !state.running,
  );
  // 活跃 run 刷新恢复订阅（脱管终结）：回放装载完成后查运行态——运行中则挂 GET
  // run/stream 续流（text_delta 等增量从挂流时刻起续；刷新前已损失的增量不追溯，
  // 轮末整轮 message 行落库回放兜底——下次重进完整）
  // 回放 reset 归属当前 sessionId 才认 loaded（防切回首帧沿用上一会话 state.loaded=true 提前触发）
  const replayReadyForCurrent = state.loaded && session !== null;
  useRunRestore(client, props.sessionId, replayReadyForCurrent, {
    onLifecycleEvent: onRunLifecycle,
    // 注册表自有队列流在跑时跳过 GET run/stream 恢复挂流（挂流前实时判定），防双通道重复增量
    shouldSkipStream: () => queueRegistry.hasActiveQueueRun(props.sessionId),
  });

  // ── 本地消息队列编排（Zed MessageQueue 纪律：运行中入本地队列，终态后逐条 FIFO）──
  const queueApprovalPending =
    Boolean(state.pendingApproval) || restoredApprovals.length > 0 || approvalBusy;
  const { pushEvent: runPushEvent } = run;
  // 衔接去重读当前回放 items 的 ref（layout effect 同步，回调触发时已为最新提交代次）
  const chatItemsRef = useRef(state.items);
  useLayoutEffect(() => {
    chatItemsRef.current = state.items;
  });
  const queueSink = useMemo<ForegroundSink>(
    () => ({
      // 队列通道事件（sink.pushEvent → useRunStream.pushEvent 只走 handleRunEvent，
      // 不经 onLifecycleEvent）：此处补同一刷新信号，队列跑出的 run 产
      // artifact_created / run_finished 时抽屉同样重拉（评审 F-1）
      pushEvent: (ev) => {
        runPushEvent(ev);
        bumpAttachmentsRefresh(ev);
      },
      addOptimisticUser: (text, id) => dispatch({ type: 'optimistic_user', text, id }),
      removeItems: (ids) => dispatch({ type: 'remove_items', ids }),
      getReplayedTexts: () => {
        const assistant: string[] = [];
        const reasoning: string[] = [];
        const items = chatItemsRef.current;
        // 只取最后一条 user 消息之后的文本进池（限定当前轮）：历史旧轮同文回复不抵消本轮新输出；
        // 无 user 行时保守返回空池——宁可不抵消补投也绝不误吞漏字。
        let lastUserIdx = -1;
        for (let i = items.length - 1; i >= 0; i -= 1) {
          const it = items[i];
          if (it && it.kind === 'message' && it.role === 'user') {
            lastUserIdx = i;
            break;
          }
        }
        if (lastUserIdx === -1) return { assistant, reasoning };
        for (let i = lastUserIdx + 1; i < items.length; i += 1) {
          const it = items[i]!;
          if (it.kind === 'message' && it.role === 'assistant') assistant.push(it.text);
          else if (it.kind === 'reasoning') reasoning.push(it.text);
        }
        return { assistant, reasoning };
      },
    }),
    [runPushEvent, dispatch, bumpAttachmentsRefresh],
  );
  useEffect(() => {
    queueRegistry.attachForeground(props.sessionId, queueSink);
    return () => queueRegistry.detachForeground(props.sessionId);
  }, [queueRegistry, props.sessionId, queueSink]);
  useEffect(() => {
    queueRegistry.setForegroundFlags(props.sessionId, {
      loaded: replayReadyForCurrent,
      running: state.running,
      approvalPending: queueApprovalPending,
    });
  }, [
    queueRegistry,
    props.sessionId,
    replayReadyForCurrent,
    state.running,
    queueApprovalPending,
  ]);

  // 运行中（含 run_status 恢复的在途标记/队列轮在途）或有队列积压才排队；非运行即发
  const handleSend = (text: string, attachments?: MessageAttachment[]) => {
    if (
      state.running ||
      queueRegistry.isBusy(props.sessionId) ||
      steerQueue.length > 0 ||
      queueRegistry.isQueuePaused(props.sessionId)
    ) {
      queueRegistry.enqueue(props.sessionId, text);
      return;
    }
    queueRegistry.noteNormalRunStart(props.sessionId);
    void run.start(text, attachments).catch((e: unknown) => {
      queueRegistry.noteNormalRunError(props.sessionId);
      msg.error(e instanceof Error ? e.message : '发送失败');
    });
  };
  // 注入当前轮（steer 不打断 run）：begin 仅标记 pending 锁防并发自动派发，条目原位保留；
  // 成功才出队，失败（含 4101/409/404/403/断网）条目从未出队天然保留原位并落盘，toast 告知
  const handleSteerNow = (id: string) => {
    if (!state.running) return;
    const item = queueRegistry.beginSteerNow(props.sessionId, id);
    if (!item) return;
    void run.steer(item.text).then(
      () => {
        queueRegistry.endSteerNow(props.sessionId, id, true);
        msg.info('已注入当前轮（不打断运行）');
      },
      (e: unknown) => {
        queueRegistry.endSteerNow(props.sessionId, id, false);
        msg.error(
          `注入当前轮失败，消息已保留在队列原位：${e instanceof Error ? e.message : '当前无活跃轮次'}`,
        );
      },
    );
  };

  // ── 队列条目编辑回填（三态补缺③，报告 §4-③ 回填式最简形态）──
  // 摘除条目（remove+persist）+ 原文透传 composer 草稿（draftBackfill seq 单向
  // 通道）——零 registry 新方法；改完再提交按当轮运行态自然分流（排队/注入/
  // 空闲直发）。「注入当前轮」失败原文还原走同一通道（composer 提交即清空，
  // 失败不丢字）
  const [draftBackfill, setDraftBackfill] = useState<{ text: string; seq: number } | null>(null);
  const backfillSeqRef = useRef(0);
  const pushDraftBackfill = useCallback(
    (backfillText: string) => {
      backfillSeqRef.current += 1;
      setDraftBackfill({ text: backfillText, seq: backfillSeqRef.current });
    },
    [],
  );
  const handleEditSteer = useCallback(
    (id: string) => {
      const item = queueRegistry.getQueue(props.sessionId).find((q) => q.id === id);
      if (!item) return;
      queueRegistry.remove(props.sessionId, id);
      pushDraftBackfill(item.text);
    },
    [queueRegistry, props.sessionId, pushDraftBackfill],
  );

  // ── 附件 vision 门控（审计 P3 #24）──
  // 当前模型 vision 能力解析：会话 modelId（null=跟随默认 → isDefault 模型）在
  // GET /api/models 列表里查 capabilities.vision。拉取失败/模型未注册/字段缺席
  // 缺省 true 不门控——能力未知不该收走功能（防误伤）
  const sessionModelId = session?.modelId ?? null;
  const [visionEnabled, setVisionEnabled] = useState(true);
  // composer 模型快切（W-NEW-14 对齐 zcode 批）：团队可用模型清单复用（vision
  // 门控同源拉取——一次请求两消费）
  const [teamModels, setTeamModels] = useState<ModelDto[]>([]);
  // 快切富菜单供应商次级说明（控件 zcode 化批）：模型项 desc=供应商名——
  // 团队供应商清单同窗拉取（listProviders 裸数组，join providerId 取名；
  // 拉取失败 desc 缺省省略不阻塞菜单）
  const [teamProviders, setTeamProviders] = useState<ProviderDto[]>([]);
  useEffect(() => {
    let alive = true;
    // Task 4.4 契约：模型清单走团队路径 /api/teams/{teamId}/models（门控降为
    // provider:read）；会话装载中/无团队归属时不拉取（vision 缺省 true 不门控）
    const teamId = session?.teamId ?? null;
    if (!teamId) return;
    void (async () => {
      try {
        // /api/teams/{teamId}/models 返回裸数组（非 Page 信封）：双形态兼容（SessionSettingsPage 同款）
        const page = await client.httpFetch<Page<ModelDto> | ModelDto[]>(
          `/api/teams/${teamId}/models`,
        );
        if (!alive || !page) return;
        const models = Array.isArray(page) ? page : (page.items ?? []);
        if (alive) setTeamModels(models);
        const model =
          (sessionModelId ? models.find((m) => m.id === sessionModelId) : undefined) ??
          models.find((m) => m.isDefault);
        if (model && alive) setVisionEnabled(model.capabilities?.vision ?? true);
      } catch {
        // 拉取失败不门控（能力未知收走功能是误伤；下次装载自动重试）
      }
    })();
    // Promise.resolve 包装：client 形态缺 listProviders（测试 stub/降级）时同步
    // throw 转 rejection——供应商名仅富菜单次级说明，失败静默（desc 缺省）
    void Promise.resolve()
      .then(() => client.listProviders(teamId))
      .then((providers) => {
        if (alive) setTeamProviders(providers);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [client, sessionModelId, session]);

  // ── composer 模型快切（W-NEW-14 对齐 zcode 批 + 控件 zcode 化批；item 218 F1
  // 「默认模型」回退语义重修）──切模型 = PATCH 会话 settings 全字段替换
  // （SessionSettingsPage 同款保存语义）：session.settings 现字段展开 +
  // modelId/providerId 替换。「默认模型」= 解析团队默认锚模型（isDefault=
  // default_chat_model_id 行，与运行时全局默认链 llm global_default 同源）显式
  // 绑定，不再发 null 双清——后端 settings PATCH 对 providerId 无解绑语义：
  // null 经 merge_json 浅合并直穿落库毒化 settings JSON（wire SessionSettings
  // .providerId 非 Option，null 反序列化失败 → GET dto.settings 静默 null →
  // 后续控件 PATCH 以 EMPTY_SETTINGS 兜底发 providerId:"" → 路由防探测门
  // ""→nil UUID→404 恒拒绝）；且 settings.modelId 字符串优先于列参与解析、null
  // 又不投影 model_id 列——旧模型原样跑，回退双不生效。显式绑锚与真默认态在
  // 解析链上落同一模型，列+JSON 双干净；毒化存量会话该笔 PATCH 以有效值覆盖
  // null 键即顺带治愈。无锚团队安全跳过不发包（warning 指路）；保存后
  // useSession reload 刷新（快切高亮跟随）。
  const onModelChange = useCallback(
    (modelId: string | null) => {
      const teamId = session?.teamId ?? null;
      if (!teamId) return;
      const patchModel = (model: ModelDto, success: string) => {
        const nextSettings = {
          ...(session?.settings ?? {}),
          modelId: model.id,
          providerId: model.providerId,
        };
        void client
          .httpFetch(`/api/sessions/${props.sessionId}`, {
            method: 'PATCH',
            json: { settings: nextSettings },
          })
          .then(() => {
            msg.success(success);
            return reloadSession();
          })
          .catch((e: unknown) => msg.error(e instanceof Error ? e.message : '模型切换失败'));
      };
      if (modelId === null) {
        const anchor = teamModels.find((m) => m.isDefault);
        if (!anchor) {
          msg.warning('团队未设置默认模型——请在供应商管理设置默认模型，或直接选择模型');
          return;
        }
        patchModel(anchor, '已切换为默认模型');
        return;
      }
      const model = teamModels.find((m) => m.id === modelId);
      if (!model) return;
      patchModel(model, `已切换模型：${model.displayName}`);
    },
    [session, teamModels, client, props.sessionId, reloadSession],
  );
  // ── 会话配置保存链（四档快切批：思考等级（会话配置气泡）与审批策略（右簇
  // 四档快切，对齐 Claude Code）两入口共用）── PATCH settings 全字段替换（同
  // 模型快切保存语义：session.settings 现字段展开 + patch 字段替换；EMPTY_SETTINGS
  // 兜底从未配置过的会话）。任务类型段 owner 裁定移除不暴露 UI（taskType 前端
  // 零写入，服务端缺省 general 静默维持）。保存后 reload 刷新；失败 toast 透出
  // 且不 reload——快切受控回显原值即天然回退（四档枚举 Backend 已定案，定案后
  // UI 已无法产生白名单外值，该分支保留为通用保存失败落点：网络失败/5xx 等）。
  const onControlChange = useCallback(
    (patch: { thinkingLevel?: string | null; approvalPolicy?: string | null }) => {
      if (!session) return;
      const nextSettings = { ...EMPTY_SETTINGS, ...(session.settings ?? {}), ...patch };
      void client
        .httpFetch(`/api/sessions/${props.sessionId}`, {
          method: 'PATCH',
          json: { settings: nextSettings },
        })
        .then(() => {
          msg.success('会话设置已更新');
          return reloadSession();
        })
        .catch((e: unknown) => msg.error(e instanceof Error ? e.message : '设置保存失败'));
    },
    [session, client, props.sessionId, reloadSession],
  );
  // B 档契约（3b2c85c）：选中态读 effective* 只读回显字段（显式值优先否则全局
  // 默认 medium/ask_when_needed——显式/默认都显具体值，「默认」标签退役）；点选
  // 仍写显式值（PATCH 全字段替换，默认值不固化——生效值不回写显式字段）
  const sessionControls = session
    ? {
        thinkingLevel: session.effectiveThinkingLevel ?? null,
        approvalPolicy: session.effectiveApprovalPolicy ?? null,
        onControlChange,
      }
    : null;

  // 快切控件数据组装（控件 zcode 化批富菜单形态 + 模型选择器常驻批——PM 派单
  // 可见性反转：控件永远在，zcode 从不隐藏；团队无模型时 options 空+空态引导项
  // 跳供应商页）：options=团队可用模型（label=displayName 纯名、desc=供应商名
  // 次级说明，团队默认模型 desc 加锚）；label=当前绑定模型 displayName
  // （null=跟随默认）；仅会话无团队归属不渲染
  const modelSelector = session?.teamId
    ? {
        value: sessionModelId,
        label: sessionModelId
          ? (teamModels.find((m) => m.id === sessionModelId)?.displayName ?? null)
          : null,
        options: teamModels.map((m) => {
          const providerName = teamProviders.find((p) => p.id === m.providerId)?.name;
          return {
            value: m.id,
            label: m.displayName,
            desc: providerName
              ? m.isDefault
                ? `${providerName} · 团队默认`
                : providerName
              : m.isDefault
                ? '团队默认'
                : undefined,
          };
        }),
        onModelChange: onModelChange,
        emptyHint:
          teamModels.length === 0
            ? {
                text: '该团队暂无可用模型——请在供应商管理为团队添加模型',
                onGo: () => navigate('/providers'),
              }
            : undefined,
      }
    : null;

  // 等待 callId 集（pending 交互态标注锚）：恢复列表（刷新态等待表）+ SSE 实时卡
  // ——命中交互生命周期卡（held/unknown 相位）升级 pending 交互态（回放与实时
  // 同一派生，withInteractionPending 承担升级 + 无证据条目的恢复卡合成）
  const liveCallId = state.pendingApproval?.callId ?? null;
  const pendingCallIds = useMemo(() => {
    const ids = new Set<string>(restoredApprovals.map((a) => a.callId));
    if (liveCallId) ids.add(liveCallId);
    return ids;
  }, [restoredApprovals, liveCallId]);
  const viewItems = useMemo(
    () => withInteractionPending(state.items, pendingCallIds, restoredApprovals),
    [state.items, pendingCallIds, restoredApprovals],
  );

  // goal ask 挂起判定（追加批 C）：goal paused 且等待表/实时审批卡存在 ask_user
  // 挂起——GoalCard 呈"等待回答"而非"已暂停"（与 ask 卡"等待你的回答"同语义，
  // 恢复执行钮不出现；ask 回答后的服务端 resume 才是恢复路径）。exec 审批挂起
  // 不算（那是"等待审批"——pause_reason 提示条已承载）。
  const goalWaitingAsk = useMemo(() => {
    if (state.goal?.status !== 'paused') return false;
    const tools = [
      ...restoredApprovals.map((a) => a.tool),
      ...(state.pendingApproval ? [state.pendingApproval.tool] : []),
    ];
    return tools.includes(ASK_USER_TOOL);
  }, [state.goal, restoredApprovals, state.pendingApproval]);

  // 轮次导航（会话内用户轮次跳转）：通知行过滤（胶囊组重构批）——子代理通知
  // 行不再出卡（纯胶囊组裁定），轮次导航同样不落"空气轮"（跳过去无内容可看）。
  // answer=该轮助手回答预览（刻度悬停浮卡副文，参照 navigator 的 assistantPreview
  // 取前 320 字）；running=末轮在途（参照 isRunning）。通知续跑自成一轮
  //（chatFlow 切轮）——其后的回复不属于该用户轮，回答预览到通知行为止
  const userTurns = useMemo<TurnEntry[]>(() => {
    const out: TurnEntry[] = [];
    const answers: string[][] = [];
    let answerOpen = false;
    viewItems.forEach((it, idx) => {
      if (it.kind === 'message' && it.role === 'user') {
        if (parseSubagentNotice(it.text)) {
          answerOpen = false;
          return;
        }
        // 无用户发言的行不落空气轮——跳过去没有用户气泡可看：纯留言板摘要行
        //（本轮只有系统引导，渲染层整行不出）/ 只有来信信封的行（渲染成来信行，
        // 不是用户发言）。预览取用户原文（摘要与来信是系统注入——与气泡同口径剥离）
        const injected = splitBoardInjected(it.text);
        if (injected.userText.trim().length === 0) {
          answerOpen = false;
          return;
        }
        out.push({
          idx,
          msgId: it.id,
          preview: injected.userText.replace(/\s+/g, ' ').trim().slice(0, 120),
          // 发送时刻（审计 P3 #22）：实时 optimistic / 回放 createdAt 双源
          time: it.timestamp,
        });
        answers.push([]);
        answerOpen = true;
      } else if (
        it.kind === 'message' &&
        it.role === 'assistant' &&
        it.text &&
        answerOpen &&
        answers.length > 0
      ) {
        answers[answers.length - 1]?.push(it.text);
      }
    });
    out.forEach((turn, i) => {
      const answer = (answers[i] ?? []).join('\n').slice(0, 320);
      if (answer) turn.answer = answer;
    });
    return out;
  }, [viewItems]);
  const navTurns = useMemo<TurnEntry[]>(() => {
    if (!state.running || userTurns.length === 0) return userTurns;
    return userTurns.map((t, i) => (i === userTurns.length - 1 ? { ...t, running: true } : t));
  }, [userTurns, state.running]);
  // 当前轮（MessageList 滚动跟随上报）+ 跳转指令（seq 递增——连跳同轮次也重触发）
  const [activeTurnMsgId, setActiveTurnMsgId] = useState<string | null>(null);
  const [turnJump, setTurnJump] = useState<TurnJump | null>(null);
  const jumpSeq = useRef(0);
  const jumpToTurn = useCallback((msgId: string) => {
    setTurnJump({ msgId, seq: ++jumpSeq.current });
  }, []);
  // 审批 runId 寻址：实时卡（本会话流）带真实 runId；恢复卡带零 UUID 占位
  //（路径参数服务端忽略，寻址键是 body.approvalId=callId，见 RESTORE_RUN_PLACEHOLDER）
  const resolveRunId = (callId: string): string =>
    state.pendingApproval?.callId === callId
      ? state.pendingApproval.runId
      : RESTORE_RUN_PLACEHOLDER;

  // ── 通知行统计（胶囊组重构批）：消息流通知行聚合为 activity 胶囊计数源——
  // 快照域未装配（GET 404）/快照空而通知行落库的历史会话兜底"已结束 N · 失败 P"
  //（快照在场时快照事实源优先，不混入）
  const noticeStats = useMemo(() => noticeStatsOf(viewItems), [viewItems]);

  const onGoalPatch = (status: string) => {
    setResumeBusy(true);
    void client
      .httpFetch<GoalSnapshot>(`/api/sessions/${props.sessionId}/goal`, {
        method: 'PATCH',
        // 状态变更（恢复 active 走服务端 resume_goal 续跑；paused 暂停 / complete
        // 标记完成——终态冻结不可逆）。回包快照即刷新源：空闲会话页无 SSE 通道
        //（GoalUpdated 只在 run 期推送），PATCH 回包（服务端事实快照）回写是
        // 唯一即时刷新路径——run 期与 SSE 推送同值幂等，非本地猜测回写
        json: { status },
      })
      .then((snap) => dispatch({ type: 'goal_loaded', goal: snap }))
      .catch(() => {
        // 失败静默：busy 复位后按钮恢复可点（服务端状态为准，GET/SSE 兜底）
      })
      .finally(() => setResumeBusy(false));
  };

  // 清除目标（后端联动批 3）：DELETE /goal——服务端行删除 + 在途轮取消；
  // goal 事件不落 session_events 且删除无快照可推（BusGoalSink 停推语义），
  // 回包成功后本地归零卡面是唯一收敛路径（goal_loaded null = "未设置"语义复用）
  const onGoalClear = () => {
    setResumeBusy(true);
    void client
      .httpFetch<GoalSnapshot | Record<string, never>>(`/api/sessions/${props.sessionId}/goal`, {
        method: 'DELETE',
      })
      .then(() => dispatch({ type: 'goal_loaded', goal: null }))
      .catch(() => {
        // 失败静默：卡面保持（服务端事实源为准，确认态 3s 自动回退可重试）
      })
      .finally(() => setResumeBusy(false));
  };

  // ── composer 上沿状态胶囊组（胶囊组重构批）：goal 胶囊 + activity 胶囊并排
  // （StatusCapsuleGroup 互斥单开——Composer 侧容器承担）。能力位门控 + 判空
  // 逻辑沿既有口径；activity 胶囊挂载条件 = 有快照（无子代理会话零占位）。
  // 原 goalIndicator 工具行插槽与消息流 footer 活跃胶囊位一并退役
  const statusCapsules =
    goalEnabled && state.goal ? (
      <GoalCard
        goal={state.goal}
        busy={resumeBusy}
        onResume={() => onGoalPatch('active')}
        onPatch={onGoalPatch}
        onClear={onGoalClear}
        waitingAsk={goalWaitingAsk}
      />
    ) : null;
  const activityCapsule =
    subagentsEnabled && subagentList.length > 0 ? (
      <SubagentActivityPill
        subagents={subagentList}
        onOpenTools={openSubagentPanel}
        onCancel={onCancelSubagent}
      />
    ) : null;
  // 通知统计兜底（快照空且通知行有终态——历史回放场景出计数胶囊；行列表仍以
  // 快照为准，无快照时面板呈空态文案）
  const noticeCapsule =
    subagentsEnabled &&
    subagentList.length === 0 &&
    (noticeStats.ended > 0 || noticeStats.failed > 0) ? (
      <SubagentActivityPill subagents={[]} noticeStats={noticeStats} />
    ) : null;

  // 审批决策（SSE 实时卡与恢复卡共用链路，callId 寻址）：决策点击即乐观落定
  // （interaction_settled——卡面立即切"已允许/已拒绝"摘要，与原 decided 禁用态
  // parity）；随后 resume run 消费决定，真实结果经 tool_call_finished 覆写摘要。
  // origin：恢复链合成卡的持久化证据（等待表条目无消息流证据时投影随 removeRestored
  // 消失——落定卡落入 items 持久承载）
  const interactionOrigin = (callId: string) => {
    const row = restoredApprovals.find((a) => a.callId === callId);
    return row ? { tool: row.tool, preview: row.preview } : undefined;
  };
  const onInteractionDecision = (callId: string, allow: boolean, remember?: RememberRequest) => {
    dispatch({
      type: 'interaction_settled',
      callId,
      decision: allow ? 'allowed' : 'denied',
      origin: interactionOrigin(callId),
    });
    setApprovalBusy(true);
    void client
      .httpFetch(`/api/runs/${resolveRunId(callId)}/approve`, {
        // 对齐 wire::dto::ApprovalDecision{approvalId, approved, ...}（camelCase）。
        // remember（后端联动批 1 粒度扩展）：面板展开且有选中建议时走结构化粒度
        // （rememberTokens 词级前缀 + rememberScope user/session 两档——offered-only
        // 服务端复核后落作用域规则）；未展开/未选 = 不记（本次放行）；
        // deny 路径后端忽略
        json: remember
          ? {
              approvalId: callId,
              approved: allow,
              rememberTokens: remember.tokens,
              rememberScope: remember.scope,
            }
          : { approvalId: callId, approved: allow },
      })
      .then(() => {
        // 决定已落 store：提交期到此为止——busy 即刻释放（多审批灰死根修）。
        // resume run 的流式期不属于「提交在途」：busy 锁到流终态会把其余审批卡
        // 的按钮全程 disabled 灰死（0.45 opacity），而重恢复轮恰在等这些决定
        // （并行挂起重派/累积挂起逐个回填）——用户实证「点同意一个其余全灰」
        // 根因。其余决定的回填走同一 approve 通道：活跃 run 的桥轮询直接消费
        //（409 活跃 run 冲突为无害兜底——决定已在 store，不丢）
        setApprovalBusy(false);
        // 回填成功（允许/拒绝都一样）→ 立即发起 resume run：框架 RESUME HELD CALLS
        // 段重新 dispatch 挂起调用并消费决定（C2 修复的闭合段——原实现回填后只能
        // 等用户手发新消息才恢复，且挂起 run 收尾即清等待表使回填永远 4101）。
        // 空文本 = 不带新用户输入的恢复 run；流式期间不再持 busy，其余审批卡
        // 保持可点（连续逐个回填不互相灰锁）
        return run.start('');
      })
      .catch(() => {
        // run 已结束竞态：服务端按幂等键丢弃并回执 200+4101（设计 §4.1，经 httpFetch
        // 归一为 ApiError）——前端不恢复卡片防重复审批；resume 中的 SSE 错误同样在此
        // 兜底不阻断 UI
      })
      .finally(() => {
        // busy 兜底释放（成功路径上方已释放——双写幂等）；approval_done 带 callId
        // 只消本决定：恢复轮重派期间兄弟调用可能已重新挂起（新 approval_requested
        // 落 pendingApproval），无条件清空会把新挂起卡的实时 pending 态误杀
        setApprovalBusy(false);
        dispatch({ type: 'approval_done', callId });
        removeRestored(callId);
      });
  };
  // 变更集批量决策（scope=invocation，借鉴 harness §7.26）：同轮全部未决兄弟
  // 一并落定——锚点寻址单次 POST（服务端按 (session, run) 聚批回填），resume
  // 一次；决定语义逐项同款（各卡终态经 approval_done 消账）
  const onInteractionBatchDecision = (allow: boolean) => {
    const ids = Array.from(pendingCallIds);
    const anchor = ids[0];
    if (anchor === undefined) return;
    for (const id of ids) {
      dispatch({
        type: 'interaction_settled',
        callId: id,
        decision: allow ? 'allowed' : 'denied',
        origin: interactionOrigin(id),
      });
    }
    setApprovalBusy(true);
    void client
      .httpFetch(`/api/runs/${resolveRunId(anchor)}/approve?scope=invocation`, {
        json: { approvalId: anchor, approved: allow },
      })
      .then(() => run.start(''))
      .catch(() => {
        // 4101 幂等竞态与单项同款（服务端丢弃回执）——不回滚卡片防重复审批
      })
      .finally(() => {
        setApprovalBusy(false);
        for (const id of ids) {
          dispatch({ type: 'approval_done', callId: id });
          removeRestored(id);
        }
      });
  };

  // ask_user 回答通道（goal P2；SSE 实时卡与恢复卡共用）：askAnswer 以
  // callId 寻址（双寻址 call_id 优先）POST /api/ask-answer。回填成功与 4101
  // 幂等回执（run 已结束/条目已清场）同口径乐观落定（答案回显卡面）防重复
  // 提交；其余错误原样抛回 InteractionCard 回退可编辑态提示。**恢复 run 与
  // approve 分支对称**（d8d20eb 对称修复）：空文本 resume run 重派挂起调用并
  // 消费回填答案（RESUME HELD CALLS）——恢复轮无订阅者即静默脱管，回答后模型
  // 回复永不实时显示。opts.declined=拒绝回答方向：固定文案走同一 ask-answer
  // 通道（后端 approve 语义注入模型），本地按 denied 落定灰显（卡面「已拒绝
  // 回答」；终局 ok+同文案回执经 decisionOfResponse 判 denied 不翻转）。
  const onInteractionAnswer = (
    callId: string,
    answer: string,
    opts?: { declined?: boolean },
  ): Promise<void> => {
    const settle = () => {
      dispatch({
        type: 'interaction_settled',
        callId,
        decision: opts?.declined ? 'denied' : 'answered',
        answer: opts?.declined ? '' : answer,
        origin: interactionOrigin(callId),
      });
      dispatch({ type: 'approval_done', callId });
      removeRestored(callId);
      // 恢复 run 与 approve 分支对称：空文本 resume run 重派挂起调用并消费回填
      // 答案；resume SSE 错误兜底吞掉不阻断 UI（对齐 approve）
      return run.start('').catch(() => {});
    };
    return client.askAnswer(callId, answer).then(
      () => settle(),
      (err: unknown) => {
        // 4101 幂等回执（run 已结束/条目已清场）同口径落定+恢复；其余错误抛回
        // 卡面回退可编辑态（不落定，可重试）
        if (err instanceof ApiError && err.envelope.code === 4101) return settle();
        throw err;
      },
    );
  };

  return (
    <div
      className="chat-page-root relative flex h-full flex-col bg-[var(--bg)] text-[var(--text)]"
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
      onDragEnd={() => {
        clearDragTimer();
        setDragActive(false);
      }}
    >
      {/* 拖拽文件全窗遮罩（对齐参照实现 Z2）：Files 拖拽悬停即覆盖（accent 半透明
          + 模糊），药丸提示「松开以添加附件」；pointer-events-none 让 drop 落到
          根容器自身——遮罩不截断投放事件 */}
      {dragActive ? (
        <div
          className="pointer-events-none absolute inset-0 z-50 flex items-center justify-center bg-[color-mix(in_srgb,var(--accent)_55%,transparent)] backdrop-blur-sm"
          data-testid="drag-overlay"
        >
          <div className="flex items-center gap-2 rounded-full border border-[var(--border)] bg-[var(--accent)] px-4 py-2 text-sm text-[var(--text)] shadow-sm">
            <Icon size={16}>{ICON_HAND}</Icon>
            <span>松开以添加附件</span>
          </div>
        </div>
      ) : null}
      {/* 顶部栏（chat-header 语言：fade-top 渐变底 + 发丝底边，左返回/中标题/右操作；
          窄视口为浮动汉堡钮让位——chat-header-top 由断点 CSS 补 padding） */}
      <header className="chat-header-top flex min-h-12 shrink-0 items-center justify-between gap-3 border-b border-[var(--border)] bg-[linear-gradient(180deg,var(--fade-top-color)_0%,transparent_100%)] px-5 py-2.5">
        <div className="flex shrink-0 items-center gap-2">
          <Link to="/sessions" className="header-link text-xs">
            ← 返回列表
          </Link>
        </div>
        <div className="min-w-0 flex-1 truncate text-center text-[13px] font-medium text-[var(--text)]">
          <SessionTitle sessionId={props.sessionId} title={session?.title ?? null} />
        </div>
        {/* 会话设置入口退役（owner 裁定：设置页功能已全被 composer 底栏两控件
            覆盖——模型绑定+思考/审批在会话配置；页面与路由随批退役）。
            header-right 挂会话附件抽屉入口（item 316 G7 F-4） */}
        <div className="header-right">
          <button
            type="button"
            className="header-link inline-flex items-center gap-1 border-0 bg-transparent text-xs"
            data-testid="chat-attachments-btn"
            aria-label="会话附件"
            title="查看本会话的附件与产物"
            onClick={() => setAttachmentsOpen(true)}
          >
            <Icon size={14}>{ICON_FILE_TEXT}</Icon>
            <span>附件</span>
          </button>
        </div>
      </header>
      {/* board 通知条（登记项 3）：BoardMessageArrived 提示信号的最小消费——
          仅在有通知时挂载，× 关闭走 board_notice_dismiss 消账 */}
      {state.boardNotice ? (
        <BoardNoticeBar
          notice={state.boardNotice}
          onDismiss={() => dispatch({ type: 'board_notice_dismiss' })}
        />
      ) : null}
      {/* 分屏行：左栏（轮次导航轨道 + 消息列表（TurnNav 无轮次时自渲染 null）+
          底部 steer 提示 + composer）+ 拖拽手柄（分屏态）+ 右侧子会话分屏面板
          （?child= 承载，分屏交互批——左栏 flex-1 自适应收窄、composer 随左栏；
          右栏通高；宽度比 30%~60% 手柄拖拽可调、localStorage 刷新保持）。拖拽中
          容器 select-none 防父流文本误选 */}
      <div
        ref={splitWrapRef}
        className={`flex min-h-0 flex-1 flex-row ${resizing ? 'select-none' : ''}`}
        data-testid="chat-split-wrap"
      >
        {/* 左栏（会话列）：消息区 + steer 提示 + composer——分屏时 composer 归
            左栏（参照实现：输入框属于会话列、右侧面板通高），非分屏形态不变 */}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="chat-main-col">
          <div className="flex min-h-0 flex-1 flex-row">
            <TurnNav turns={navTurns} activeMsgId={activeTurnMsgId} onJump={jumpToTurn} />
            <MessageList
              items={viewItems}
              loading={!state.loaded}
              loadFailed={state.loadFailed}
              running={state.running}
              interactionBusy={approvalBusy}
              turnJump={turnJump}
              onActiveTurnChange={setActiveTurnMsgId}
              onInteractionDecision={onInteractionDecision}
              onInteractionBatchDecision={
                pendingCallIds.size > 1 ? onInteractionBatchDecision : undefined
              }
              onInteractionAnswer={onInteractionAnswer}
              // 错误条重试（对齐参照实现 Z8）：语义 = resume run（空文本恢复——与审批
              // 回填恢复链同款）；resume SSE 错误兜底吞掉不阻断 UI
              onErrorRetry={() => void run.start('').catch(() => {})}
              // 子智能体启动行点击 → 按实例 id 匹配快照开分屏（参照 Ggn 的
              // agentSummaryAction：在右侧打开子会话）；子代理完成通知不在消息流
              // 渲染（通知改面板方案），开分屏统一走活动面板的子智能体目录
              onOpenSubagent={(id) => {
                const snap = state.subagents[id];
                if (snap) openSubagentPanel(snap);
              }}
              // 子代理快照表：启动行的实时状态 / 当前动作 + 通信族行的目标名数据源
              subagents={state.subagents}
            />
          </div>
          {/* steer 注入内联提示（steer_accepted 消费）：3 秒自动消退（组件侧计时消账；
              onDone 用 useCallback 稳定引用——内联箭头每次渲染新函数会重置计时器） */}
          {state.steerNote ? (
            <SteerNotice key={state.steerNote.id} onDone={dismissSteerNote} />
          ) : null}
          {/* 子代理消息流呈现收口（胶囊组重构批）：独立卡/活跃胶囊 footer 位退役
              ——消息流内子代理呈现 = 纯胶囊组（composer 上沿） */}
          {/* 交互生命周期卡在消息流内呈现（MessageList → InteractionCard）：pending
              交互态（ask 输入回答 / shell 审批单卡全生命周期）与 settled/held 摘要态
              同卡贯通，底部不再另挂审批卡 */}
          {/* 底部行：composer 左缘与消息正文同缘——轮次导航轨道在流内占位时
              留出同宽占位（右缘由 --msg-gutter 槽宽对齐）；steer 提示随框同缩进 */}
          <div className="flex flex-row" data-testid="chat-bottom-row">
            {userTurns.length > 0 ? <div className="turn-nav-space" aria-hidden="true" /> : null}
            <div className="flex min-w-0 flex-1 flex-col">
              <Composer
                running={state.running}
                modelSelector={modelSelector}
                sessionControls={sessionControls}
                upload={(file) =>
                  session?.teamId
                    ? client.upload(session.teamId, file)
                    : Promise.reject(new Error('会话无团队归属，无法上传'))
                }
                // 附件服务端删除（uploads DELETE 触发点）：移除已上传未发送的
                // chip 时同步清理服务端行+对象（硬删端点 DELETE /api/files/{id}）
                deleteFile={(id) => client.deleteFile(id)}
                // 附件 vision 门控（审计 P3 #24）：无 VL 模型拒收图片项 + 提示行
                visionEnabled={visionEnabled}
                // 空闲直发新一轮（run.start 乐观气泡 + attachments 透传）；被占用则排队
                onSend={(text, attachments) => handleSend(text, attachments)}
                // 拖拽文件入会话（对齐参照实现 Z2）：全窗 drop 的文件经 seq 触发注入
                // composer 附件草稿（pickFiles 同链路——上传/预览/chips 与「+」共用），
                // 运行中拖入也收（草稿保留待下轮发送语义）
                dropFiles={dropPayload}
                // 本地消息队列（Zed MessageQueue 纪律）：运行中回车只入本地可见队列
                //（localStorage 按 sessionId 持久化），不调 POST /steer；终态后按 FIFO
                // 逐条作为新一轮发送（每条独立 user bubble，一条一轮不批排干）。
                // 期B B3 steer 多模态 + 三态提交选择（报告 §4-②）：带附件草稿的
                // 运行中提交 = 显式注入当前轮（POST /steer 携带 UploadAck.id，
                // 不打断运行）——附件是「本轮就要看」的意图信号，不走下轮队列，
                // 不随提交去向选择漂移；纯文本按 plan 分流：queue 默认排队（既有
                // 语义）；injectNow 立即注入当前轮（失败原文回填输入框——composer
                // 提交即清空，不丢字）；nextRound 入队并移到队首（当前轮终态后
                // FIFO 自动派发首个发出——Zed Send Now 等价形态）
                onSteer={(text, attachments, plan = 'queue') => {
                  if (attachments?.length) {
                    void run.steer(text, attachments).then(
                      () => msg.info('已注入当前轮（不打断运行）'),
                      (e: unknown) =>
                        msg.error(
                          `注入失败，消息已保留在输入框：${e instanceof Error ? e.message : '当前无活跃轮次'}`,
                        ),
                    );
                    return;
                  }
                  if (plan === 'injectNow') {
                    void run.steer(text).then(
                      () => msg.info('已注入当前轮（不打断运行）'),
                      (e: unknown) => {
                        pushDraftBackfill(text);
                        msg.error(
                          `注入当前轮失败，原文已回填输入框：${e instanceof Error ? e.message : '当前无活跃轮次'}`,
                        );
                      },
                    );
                    return;
                  }
                  const entry = queueRegistry.enqueue(props.sessionId, text);
                  if (plan === 'nextRound') queueRegistry.promote(props.sessionId, entry.id);
                }}
                onCancel={() => {
                  run.cancel();
                  queueRegistry.noteLocalCancel(props.sessionId);
                }}
                steerQueue={steerQueue}
                onRemoveSteer={(id) => queueRegistry.remove(props.sessionId, id)}
                onEditSteer={handleEditSteer}
                draftBackfill={draftBackfill}
                onSteerNow={handleSteerNow}
                // 审批挂起收窄（item 331 挂起降噪 §三.4）：canSteerNow 只在「确有
                // 活跃运行轮且无审批挂起」时为真——挂起/挂起恢复窗隐藏队列条目注入钮
                // （A9：held 后注入 4101、短窗注入与「即将挂起」竞态）；canAutoDispatch
                // 挂起期本就不派发，注入钮在场是误导
                canSteerNow={state.running && !queueApprovalPending}
                // 审批挂起合成信号直传 composer（挂起降噪：去向菜单锁定强制排队 +
                // 队列头/占位文案分流——信号源现成 queueApprovalPending，零新判定）
                approvalPending={queueApprovalPending}
                queuePaused={queuePaused}
                onResumeQueue={() => queueRegistry.resumeQueue(props.sessionId)}
                onClearQueue={() => queueRegistry.clearQueue(props.sessionId)}
                // composer 上沿状态胶囊组（胶囊组重构批）：goal+activity 并排互斥单开
                //（StatusCapsuleGroup 容器在 Composer 侧；goal 五回调/判定装配原样）
                statusCapsules={
                  statusCapsules || activityCapsule || noticeCapsule ? (
                    <>
                      {statusCapsules}
                      {activityCapsule}
                      {noticeCapsule}
                    </>
                  ) : undefined
                }
                // 上下文容量圆环（参照实现 Zed 式位置：composer 工具行左端；悬停显面板）
                usage={state.usage}
                // 占位文案分流（参照 chat.placeholder）：有历史走「提出后续修改要求」
                hasHistory={state.items.length > 0}
              />
            </div>
          </div>
        </div>
        {childSessionId ? (
          <>
            {/* 分隔带拖拽手柄（追加批）：细条常驻（可拖暗示），hover/拖拽中显宽
                高亮（doing 色）；pointer capture 拖拽实时改右栏占比、松手落盘
                localStorage。手柄接管原面板 border-l 分隔语义 */}
            <div
              data-testid="split-resize-handle"
              data-resizing={resizing ? 'true' : undefined}
              role="separator"
              aria-orientation="vertical"
              aria-label="拖动调整分屏宽度"
              onPointerDown={onResizeStart}
              onPointerMove={onResizeMove}
              onPointerUp={onResizeEnd}
              onPointerCancel={onResizeEnd}
              className={`relative w-[3px] shrink-0 cursor-col-resize bg-[var(--border-hover)] transition-[width,background-color] duration-150 hover:w-[6px] hover:bg-[var(--doing)] ${
                resizing ? 'w-[6px] bg-[var(--doing)]' : ''
              }`}
            />
            <SubagentSessionPanel
              childSessionId={childSessionId}
              snapshot={childSnapshot}
              widthPct={splitRatio}
              onClose={closeSubagentPanel}
            />
          </>
        ) : null}
      </div>
      {/* 会话附件抽屉（F-4）：不占 ?child= 分屏槽位，与分屏宽度比/记忆零耦合 */}
      <SessionAttachmentsDrawer
        open={attachmentsOpen}
        sessionId={props.sessionId}
        refreshSeq={attachmentsRefreshSeq}
        onClose={() => setAttachmentsOpen(false)}
      />
    </div>
  );
}
