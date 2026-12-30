// 本地消息队列（对齐 Zed MessageQueue / cortex 前端队列纪律：运行中回车只进前端
// 本地队列，不立即调 /steer 中轮注入；当前轮到达自然终态 run_finished 且空闲、无待
// 审批时按 FIFO 逐条作为新一轮发送，一条一轮，上一条新轮终态才发下一条）。
//
// 关键纪律（独立评审返工后口径）：
// - 用户点停止或收到非挂起 run_interrupted → paused=true + cancelling 吸收取消，绝不
//   自动续发下一条；可见「已暂停」+「恢复队列」+「清空」入口，恢复后才 FIFO 派发。
// - 按 sessionId 隔离 + localStorage 持久化（key = adk.steerQueue.{sessionId}）。
// - 审批簿记 sseApprovalPending 在 run_started / run_finished / run_error / 非挂起
//   run_interrupted / approval_resolved 显式复位，审批回填恢复后轮次结束即恢复派发。
// - 流内 run_started 前 run_error：后端 persist_user_turn_on_failure 可能已把 user
//   turn 落库（service.rs:250-258）——先查会话事件历史核实：已落库则保留用户泡与
//   错误条（与刷新回放一致）、重试只发空文本恢复轮不再二次注入原文；HTTP 层未进
//   流早退（409 等）后端未落库才删泡退回队列。
// - 切回在途队列轮：以 reducer 回放 reset 完成（loaded=true）为代次边界，后台未投递
//   事件在 reset 后一次性衔接回放（先补 run_started 恢复 running=true 与打断钮，再补
//   未投递增量），既不丢字也不重复 push；未 loaded 前不向 reducer 投递防 reset 抹除。
// - 后台会话队列轮显示事件只在本闭包消费，绝不碰前台 reducer/输入/滚动/路由。

import type { ApiClient } from '@/api/client';
import type { SseEvent } from '@/api/types';
import { msg } from '@/feedback';
import { RUN_HELD_REASON } from '@/state/chat';

export interface QueueItem {
  id: string;
  text: string;
  /** 单调递增入队序号：退回队列按原 FIFO 位置归位 */
  seq: number;
  /** 早退退回项记录的派发前 ordinal 水位（恢复前按 ordinal > watermark 复核是否已落库） */
  watermark?: number;
}

export const QUEUE_STORAGE_PREFIX = 'adk.steerQueue.';

export function queueStorageKey(sessionId: string): string {
  return `${QUEUE_STORAGE_PREFIX}${sessionId}`;
}

function loadPersisted(sessionId: string): QueueItem[] {
  try {
    const raw = localStorage.getItem(queueStorageKey(sessionId));
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const out: QueueItem[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== 'object') continue;
      const o = item as Record<string, unknown>;
      if (typeof o['id'] !== 'string' || typeof o['text'] !== 'string') continue;
      out.push({
        id: o['id'],
        text: o['text'],
        seq: typeof o['seq'] === 'number' ? o['seq'] : 0,
        ...(typeof o['watermark'] === 'number' ? { watermark: o['watermark'] } : {}),
      });
    }
    out.sort((a, b) => a.seq - b.seq);
    return out;
  } catch {
    return [];
  }
}

function persist(sessionId: string, items: QueueItem[]): void {
  try {
    if (items.length === 0) localStorage.removeItem(queueStorageKey(sessionId));
    else localStorage.setItem(queueStorageKey(sessionId), JSON.stringify(items));
  } catch {
    // localStorage 不可用（隐私模式/容量满）：队列仍在本内存注册表生效
  }
}

export interface ForegroundSink {
  pushEvent(event: SseEvent): void;
  addOptimisticUser(text: string, id: string): void;
  removeItems(ids: string[]): void;
  /** 衔接时读取当前 reducer（回放 reset 后）已渲染的 assistant 正文与 reasoning 文本 */
  getReplayedTexts(): { assistant: string[]; reasoning: string[] };
}

interface ActiveQueueRun {
  entry: QueueItem;
  token: number;
  abort: AbortController;
  bubbleId: string;
  sawRunStarted: boolean;
  startEvent: SseEvent | null;
  /** 单一保序衔接日志：事件到达时不预删 delta，原序记录本轮未确认增量与事件；
   *  衔接时按回放实际渲染文本对齐去重后只保留快照尚未覆盖的增量段 */
  pendingLog: SseEvent[];
  /** 本次 POST /run 发出前查询到的最大 ordinal 水位 */
  watermark: number;
  /** 已为其投递 run_started/衔接回放的当前 reducer 代次（attach 代次号） */
  presentedGen: number;
  /** 空文本恢复轮（核实 user turn 已落库后恢复）：不重复注入文本、不产新 optimistic 气泡 */
  resumeOnly: boolean;
  /** 异步终态核查进行中（防同一流重复事件二次处理） */
  settling: boolean;
}

interface SessionSlot {
  items: QueueItem[];
  running: boolean;
  /** 普通 run（用户空闲直发 / 审批回填 resume）已发起未到终态的占用标记 */
  busy: boolean;
  statusKnown: boolean;
  sseApprovalPending: boolean;
  uiApprovalPending: boolean;
  paused: boolean;
  /** 点停止后等待服务端旧轮退场的吸收阻断标记（连同 paused 阻断一切自动派发） */
  cancelling: boolean;
  activeQueueRun: ActiveQueueRun | null;
  dispatchScheduled: boolean;
  checkingPersisted: boolean;
  steerNowPending: Set<string>;
  attached: boolean;
  loaded: boolean;
  generation: number;
  watchAbort: AbortController | null;
  probeSeq: number;
  /** F-1：run_status 探针在途（落定前禁止自动派发，且陈旧 flags.running=false 不覆盖运行态） */
  restoring: boolean;
  /** F-1：最近一次探针/流 run_started 确认的服务端运行态 latch（未落定终态前不被陈旧 false 覆写） */
  probeRunning: boolean;
  cancelRetryTimer: ReturnType<typeof setTimeout> | null;
  cancelRetrySeq: number;
  /** ③已缓存本会话已知最大 ordinal（增量游标起点，null=未初始化） */
  knownMaxOrdinal: number | null;
}

function createSlot(sessionId: string): SessionSlot {
  return {
    items: loadPersisted(sessionId),
    running: false,
    busy: false,
    statusKnown: false,
    sseApprovalPending: false,
    uiApprovalPending: false,
    paused: false,
    cancelling: false,
    activeQueueRun: null,
    dispatchScheduled: false,
    checkingPersisted: false,
    steerNowPending: new Set(),
    attached: false,
    loaded: false,
    generation: 0,
    watchAbort: null,
    probeSeq: 0,
    restoring: false,
    probeRunning: false,
    cancelRetryTimer: null,
    cancelRetrySeq: 0,
    knownMaxOrdinal: null,
  };
}

function isApprovalBlocked(s: SessionSlot): boolean {
  return s.sseApprovalPending || s.uiApprovalPending;
}

function isConflictError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const status = (err as { status?: unknown }).status;
  const code = (err as { envelope?: { code?: unknown } }).envelope?.code;
  return status === 409 || code === 4002;
}

function errorIsHttpStatus(err: unknown): boolean {
  return err !== null && typeof err === 'object' && 'status' in err;
}

function errorMessageOf(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err) return err;
  return '服务端未接收';
}

export class SteerQueueRegistry {
  private slots = new Map<string, SessionSlot>();
  private listeners = new Set<() => void>();
  private foregroundSid: string | null = null;
  private sink: ForegroundSink | null = null;
  private seqCounter = 0;
  private tokenCounter = 0;
  private version = 0;

  constructor(private client: ApiClient) {}

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private notify(): void {
    this.version += 1;
    for (const l of this.listeners) l();
  }

  getVersion = (): number => this.version;

  getQueue = (sessionId: string): QueueItem[] => this.slot(sessionId).items;

  private slot(sessionId: string): SessionSlot {
    let s = this.slots.get(sessionId);
    if (!s) {
      s = createSlot(sessionId);
      for (const q of s.items) {
        if (q.seq > this.seqCounter) this.seqCounter = q.seq;
      }
      this.slots.set(sessionId, s);
    }
    return s;
  }

  hasActiveQueueRun(sessionId: string): boolean {
    return this.slot(sessionId).activeQueueRun !== null;
  }

  /** 会话是否有在途占用（SSE 运行标记 / 本地已发起未终态 / 在途队列轮 / 取消收尾中） */
  isBusy(sessionId: string): boolean {
    const s = this.slot(sessionId);
    return s.running || s.busy || s.cancelling || s.activeQueueRun !== null;
  }

  isApprovalPending(sessionId: string): boolean {
    return isApprovalBlocked(this.slot(sessionId));
  }

  isQueuePaused(sessionId: string): boolean {
    return this.slot(sessionId).paused;
  }

  isForegroundReady(sessionId: string, attached: boolean, loaded: boolean): boolean {
    return this.foregroundSid === sessionId && attached && loaded && this.sink !== null;
  }

  /** 入队只追加并持久化：不解除暂停（暂停须显式点「恢复队列」，停止吸收语义） */
  enqueue(sessionId: string, text: string): QueueItem {
    const s = this.slot(sessionId);
    this.seqCounter += 1;
    const entry: QueueItem = {
      id: `q-${Date.now().toString(36)}-${this.seqCounter}-${Math.random().toString(36).slice(2, 8)}`,
      text,
      seq: this.seqCounter,
    };
    s.items = [...s.items, entry];
    persist(sessionId, s.items);
    this.notify();
    this.tryAutoDispatch(sessionId);
    return entry;
  }

  remove(sessionId: string, id: string): void {
    const s = this.slot(sessionId);
    const next = s.items.filter((q) => q.id !== id);
    if (next.length === s.items.length) return;
    s.items = next;
    persist(sessionId, s.items);
    this.notify();
  }

  clearQueue(sessionId: string): void {
    const s = this.slot(sessionId);
    s.items = [];
    persist(sessionId, s.items);
    this.notify();
  }

  /** 「恢复队列」显式入口：解除暂停并（必要时）按最新 run_status 确认无在途后 FIFO 派发 */
  resumeQueue(sessionId: string): void {
    const s = this.slot(sessionId);
    s.paused = false;
    // 先按最新 GET /run 核实服务端在途（清理断流残留 busy/cancelling）再自动派发
    this.probeRunStatus(sessionId, s.attached);
    this.notify();
  }

  // ── 立即注入当前轮（steer 不打断 run）：请求期间保留原队列项原位不动 ──
  beginSteerNow(sessionId: string, id: string): QueueItem | null {
    const s = this.slot(sessionId);
    if (s.steerNowPending.has(id)) return null;
    const item = s.items.find((q) => q.id === id) ?? null;
    if (!item) return null;
    s.steerNowPending.add(id);
    this.notify();
    return item;
  }

  endSteerNow(sessionId: string, id: string, success: boolean): void {
    const s = this.slot(sessionId);
    s.steerNowPending.delete(id);
    if (success) {
      s.items = s.items.filter((q) => q.id !== id);
    } else {
      // 失败：条目从未出队（原 FIFO 位置与 localStorage 始终保留原文），暂停自动发送
      s.paused = true;
    }
    persist(sessionId, s.items);
    this.notify();
  }

  /**
   * 「下轮优先直发」（三态提交选择，调查报告 §4-②）：条目移到队首——当前轮
   * 自然终态后 FIFO 自动派发即首个发出（跳过原入队序；Zed Send Now 的等价
   * 形态：该条目成为当前中断后的下一输入）。仅重排不触发派发（运行中/暂停态
   * 重排即可，canAutoDispatch 挡在派发面）；seq 保持原值——早退退回按原 FIFO
   * 位归位的 restoreEntryAtFifoPosition 语义不受影响。已在队首幂等。
   */
  promote(sessionId: string, id: string): void {
    const s = this.slot(sessionId);
    const idx = s.items.findIndex((q) => q.id === id);
    if (idx <= 0) return;
    const items = [...s.items];
    const entry = items.splice(idx, 1)[0];
    if (!entry) return;
    items.unshift(entry);
    s.items = items;
    persist(sessionId, s.items);
    this.notify();
  }

  noteNormalRunStart(sessionId: string): void {
    const s = this.slot(sessionId);
    this.stopCancelRetry(s);
    s.busy = true;
    s.paused = false;
    s.cancelling = false;
    this.notify();
  }

  noteNormalRunError(sessionId: string): void {
    const s = this.slot(sessionId);
    s.busy = false;
    s.running = false;
    this.notify();
  }

  /** 本地打断：置 paused+cancelling 吸收取消，绝不清零 running/busy 抢跑，不自动派发 */
  noteLocalCancel(sessionId: string): void {
    const s = this.slot(sessionId);
    s.paused = true;
    s.cancelling = true;
    s.sseApprovalPending = false;
    this.stopCancelRetry(s);
    this.notify();
    // ①首探 running:true 退避重探：本地流已 abort 收不到终态，须主动轮询服务端 run_status
    this.startCancelProbeLoop(sessionId);
  }

  attachForeground(sessionId: string, sink: ForegroundSink): void {
    const prevSid = this.foregroundSid;
    if (prevSid && prevSid !== sessionId) {
      this.detachForeground(prevSid);
    }
    const s = this.slot(sessionId);
    s.watchAbort?.abort();
    s.watchAbort = null;
    // 新 reducer 代次：在回放 reset 完成（loaded=true 回写）前不向 reducer 投递队列流事件
    s.generation += 1;
    s.loaded = false;
    this.foregroundSid = sessionId;
    this.sink = sink;
    s.attached = true;
    if (s.cancelling) this.startCancelProbeLoop(sessionId);
    else this.probeRunStatus(sessionId, true);
    this.notify();
  }

  detachForeground(sessionId: string): void {
    const s = this.slot(sessionId);
    this.stopCancelRetry(s);
    s.attached = false;
    s.loaded = false;
    if (this.foregroundSid === sessionId) {
      this.foregroundSid = null;
      this.sink = null;
    }
    this.notify();
    // 切走后普通 run 的本地 SSE 已被 useRunStream 中止：清本地 busy 占用并交给
    // 后台状态探针接管该会话的终态观察与队列自动派发（paused/cancelling 仍然生效）。
    s.busy = false;
    if (s.items.length > 0 && !s.activeQueueRun) {
      this.startBackgroundWatch(sessionId);
    }
  }

  setForegroundFlags(
    sessionId: string,
    flags: { loaded: boolean; running: boolean; approvalPending: boolean },
  ): void {
    const s = this.slot(sessionId);
    s.uiApprovalPending = flags.approvalPending;
    if (flags.running) {
      s.running = true;
      s.statusKnown = true;
      s.probeRunning = true;
    } else if (
      // F-1：刷新恢复探针在途/已确认服务端运行态期间，绝不被陈旧 flags.running=false 覆写
      !s.restoring &&
      !s.probeRunning &&
      s.statusKnown &&
      !s.busy &&
      !s.activeQueueRun
    ) {
      s.running = false;
    }
    s.loaded = flags.loaded;
    // ④切回衔接：回放 reset 已落定（loaded=true 的 effect 晚于 reset dispatch 提交）后，
    // 对在途队列轮一次性补投 run_started（恢复 running=true 与打断钮）+ 未投递增量，
    // 每代次只做一次（presentedGen 去重），杜绝 reset 前投递被抹或漏 run_started 假空闲。
    const active = s.activeQueueRun;
    if (
      s.loaded &&
      active &&
      active.sawRunStarted &&
      active.presentedGen !== s.generation &&
      s.attached &&
      this.foregroundSid === sessionId &&
      this.sink
    ) {
      active.presentedGen = s.generation;
      this.catchUpQueueRun(active);
      s.running = true;
    }
    this.tryAutoDispatch(sessionId);
  }

  /**
   * 普通 run 主流 / 刷新恢复流（useRunStream.start / useRunRestore）的 SSE 生命周期旁路。
   */
  handleStreamEvent(sessionId: string, ev: SseEvent): void {
    const s = this.slot(sessionId);
    switch (ev.type) {
      case 'run_started':
        this.stopCancelRetry(s);
        s.running = true;
        s.probeRunning = true;
        s.busy = true;
        s.statusKnown = true;
        s.sseApprovalPending = false; // 新轮开启即旧挂起已被消费/替换（②审批锁复位）
        this.notify();
        return;
      case 'approval_requested':
        s.sseApprovalPending = true;
        this.notify();
        return;
      case 'approval_resolved':
        // 本条审批已决：本地 SSE 挂起标记复位；是否仍有其它待审批由 uiApprovalPending
        //（React 实时 pendingApproval + 等待表 restoredApprovals）继续把关
        s.sseApprovalPending = false;
        this.notify();
        return;
      case 'run_finished': {
        this.stopCancelRetry(s);
        const hadLocalStream = s.activeQueueRun !== null;
        s.running = false;
        s.probeRunning = false;
        s.busy = false;
        s.cancelling = false;
        s.statusKnown = true;
        s.sseApprovalPending = false; // 轮次完成复位审批锁（②）
        this.notify();
        // paused 为 true（如点过停止吸收取消）时 tryAutoDispatch 内部 canAutoDispatch 自挡
        if (!hadLocalStream) this.tryAutoDispatch(sessionId);
        return;
      }
      case 'run_interrupted': {
        this.stopCancelRetry(s);
        s.running = false;
        s.probeRunning = false;
        s.busy = false;
        s.cancelling = false;
        s.statusKnown = true;
        if (ev.reason === RUN_HELD_REASON) {
          s.sseApprovalPending = true;
          // 审批挂起非真正空闲终态：不自动派发（保留既有 paused 状态）
          this.notify();
          return;
        }
        // ①非挂起中断（用户取消/上游中断等）：显式复位审批锁，但队列必须吸收取消进暂停
        s.sseApprovalPending = false;
        s.paused = true;
        this.notify();
        return;
      }
      case 'run_error':
        this.stopCancelRetry(s);
        s.running = false;
        s.probeRunning = false;
        s.busy = false;
        s.cancelling = false;
        s.sseApprovalPending = false; // ②错误终态复位审批锁
        if (s.activeQueueRun === null) s.paused = true;
        this.notify();
        return;
      default:
        return;
    }
  }

  private static readonly CANCEL_RETRY_DELAYS_MS = [100, 200, 300, 500, 800];
  private static readonly CANCEL_RETRY_TOTAL_MS = 4000;

  /** 清理取消重探定时器并作废代次 token（切会话/新发起轮/终态到达均调，防迟到污染） */
  private stopCancelRetry(s: SessionSlot): void {
    if (s.cancelRetryTimer !== null) {
      clearTimeout(s.cancelRetryTimer);
      s.cancelRetryTimer = null;
    }
    s.cancelRetrySeq += 1;
  }

  /** ①停止取消的有限退避轮询（约 4s 预算封顶；超时仍 running:true 也解除本地 busy 锁） */
  private startCancelProbeLoop(sessionId: string): void {
    const s = this.slot(sessionId);
    this.stopCancelRetry(s);
    const seq = s.cancelRetrySeq;
    const deadline = Date.now() + SteerQueueRegistry.CANCEL_RETRY_TOTAL_MS;
    let attempt = 0;

    const scheduleNext = () => {
      if (s.cancelRetrySeq !== seq || !s.cancelling) return;
      const remain = deadline - Date.now();
      if (remain <= 0) {
        // 终极兜底超时：服务端状态迟迟未翻 false，也解除本地 busy/cancelling 锁定，
        // 队列保持 paused=true 明示用户（暂停态不自动派发任何队列项）
        s.cancelling = false;
        s.busy = false;
        if (!s.activeQueueRun) s.running = false;
        s.paused = true;
        s.cancelRetryTimer = null;
        msg.warning(
          '取消收尾等待超时：已解除本地发送锁定并暂停队列自动发送；若旧轮仍在服务端运行，可稍后点「恢复队列」',
        );
        this.notify();
        return;
      }
      const delays = SteerQueueRegistry.CANCEL_RETRY_DELAYS_MS;
      const delay = Math.min(delays[Math.min(attempt, delays.length - 1)] ?? 800, remain);
      attempt += 1;
      s.cancelRetryTimer = setTimeout(() => {
        s.cancelRetryTimer = null;
        tick();
      }, delay);
    };

    const tick = () => {
      if (s.cancelRetrySeq !== seq || !s.cancelling) return;
      void Promise.resolve()
        .then(() =>
          this.client.httpFetch<{ running: boolean; runId?: string }>(
            `/api/sessions/${sessionId}/run`,
          ),
        )
        .then(
          (st) => {
            if (s.cancelRetrySeq !== seq || !s.cancelling) return;
            s.statusKnown = true;
            if (st && st.running === false) {
              // 服务端已确认退场：清 busy/cancelling（paused 保持已暂停，等用户显式恢复队列）
              s.probeRunning = false;
              s.cancelling = false;
              s.busy = false;
              if (!s.activeQueueRun) s.running = false;
              this.notify();
              return;
            }
            s.probeRunning = true;
            s.running = true;
            this.notify();
            scheduleNext();
          },
          () => {
            // GET 查询网络失败也按退避继续重试直至预算耗尽
            if (s.cancelRetrySeq !== seq || !s.cancelling) return;
            scheduleNext();
          },
        );
    };
    tick();
  }

  /**
   * ②衔接时按回放实际渲染文本对齐去重（事件到达时绝不预删 delta）：
   * 连续同类型 text/thinking 增量合并成段（对应一个模型步的累计输出），用回放 reset
   * 后已渲染文本池逐个配对消费——配中说明快照已含该步正文（含纯文本步已完结无工具锚点）
   * → 跳过投递并从 pendingLog 释放；未配中说明是 stale 快照未含或仍在流式段 → 按序补发
   * 并留在 nextLog 供后续代次核对。非增量工具/审批事件按日志原序随位置投递（工具卡按
   * callId upsert 幂等），投递后不再驻留 nextLog。满足 a 不漏、b 不重、c 保序、d 裁剪。
   */
  private catchUpQueueRun(active: ActiveQueueRun): void {
    if (!this.sink) return;
    const sink = this.sink;
    const startEv = active.startEvent ?? ({ type: 'run_started', runId: '' } as SseEvent);
    // 先取 reset 后的回放文本池，再补 run_started 恢复运行态
    const replay = sink.getReplayedTexts();
    const asstPool = [...replay.assistant];
    const thinkPool = [...replay.reasoning];
    const consumeMatch = (pool: string[], text: string): boolean => {
      const key = text.trim();
      if (!key) return true;
      const idx = pool.findIndex((t) => t.trim() === key);
      if (idx === -1) return false;
      pool.splice(idx, 1);
      return true;
    };

    sink.pushEvent(startEv);
    const nextLog: SseEvent[] = [];
    let i = 0;
    while (i < active.pendingLog.length) {
      const ev = active.pendingLog[i]!;
      if (ev.type === 'text_delta' || ev.type === 'thinking_delta') {
        const type = ev.type;
        const group: SseEvent[] = [];
        let joined = '';
        while (i < active.pendingLog.length && active.pendingLog[i]?.type === type) {
          const cur = active.pendingLog[i]!;
          group.push(cur);
          if (cur.type === 'text_delta' || cur.type === 'thinking_delta') joined += cur.delta;
          i += 1;
        }
        if (consumeMatch(type === 'text_delta' ? asstPool : thinkPool, joined)) {
          continue; // 快照已包含 → 不投递且从 nextLog 释放
        }
        for (const d of group) sink.pushEvent(d);
        nextLog.push(...group);
        continue;
      }
      sink.pushEvent(ev);
      i += 1;
    }
    active.pendingLog = nextLog;
  }

  private probeRunStatus(sessionId: string, forForeground: boolean): void {
    const s = this.slot(sessionId);
    const probeSeq = ++s.probeSeq;
    s.restoring = true;
    void Promise.resolve()
      .then(() =>
        this.client.httpFetch<{ running: boolean; runId?: string }>(
          `/api/sessions/${sessionId}/run`,
        ),
      )
      .then(
        (st) => {
          if (s.probeSeq !== probeSeq) return;
          s.restoring = false;
          if (forForeground && (this.foregroundSid !== sessionId || !s.attached)) return;
          s.statusKnown = true;
          if (st && typeof st.running === 'boolean') {
            s.probeRunning = st.running;
            if (st.running) {
              s.running = true;
            } else {
              // ①停止卡死根修：服务端注册表已确认无活跃 run——同步清普通轮残留 busy
              //（abort 被 consumeSseStream 吞掉致 run.start resolve、终态帧丢失的场景）
              s.cancelling = false;
              s.busy = false;
              if (!s.activeQueueRun) s.running = false;
            }
          }
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
        () => {
          if (s.probeSeq !== probeSeq) return;
          s.restoring = false;
          s.statusKnown = true;
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
      );
  }

  private canAutoDispatch(sessionId: string, s: SessionSlot): boolean {
    if (s.restoring) return false;
    if (s.items.length === 0 || s.paused || s.cancelling || s.checkingPersisted) return false;
    if (s.steerNowPending.size > 0) return false;
    if (s.activeQueueRun !== null || s.busy || s.running) return false;
    if (isApprovalBlocked(s)) return false;
    if (!s.statusKnown) return false;
    if (s.attached && this.foregroundSid === sessionId) {
      if (!s.loaded) return false;
    }
    return true;
  }

  private tryAutoDispatch(sessionId: string): void {
    const s = this.slot(sessionId);
    if (!this.canAutoDispatch(sessionId, s)) return;
    if (s.dispatchScheduled) return;
    s.dispatchScheduled = true;
    queueMicrotask(() => {
      s.dispatchScheduled = false;
      if (this.canAutoDispatch(sessionId, s)) this.dispatchNext(sessionId);
    });
  }

  private restoreEntryAtFifoPosition(sessionId: string, entry: QueueItem): void {
    const s = this.slot(sessionId);
    if (s.items.some((q) => q.id === entry.id)) return;
    const items = [...s.items];
    let insertAt = items.findIndex((q) => q.seq > entry.seq);
    if (insertAt === -1) insertAt = items.length;
    items.splice(insertAt, 0, entry);
    s.items = items;
    persist(sessionId, s.items);
  }

  /**
   * HTTP 未进流早退（服务端未落 user turn）：删 optimistic 泡、退回原队列项；
   * 真实冲突/停止保持 paused 吸收（含已暂停提示），恢复竞态冲突（探针在途或已确认
   * 服务端仍在跑的 409+4002）只退回队首不污染 paused——等原轮终态 FIFO 自动续发。
   */
  private requeueUnacceptedEntry(
    sessionId: string,
    active: ActiveQueueRun,
    reason: string,
    opts?: { recoveryRace?: boolean },
  ): void {
    const s = this.slot(sessionId);
    s.activeQueueRun = null;
    s.busy = false;
    s.sseApprovalPending = false;
    const cleanEntry: QueueItem = {
      id: active.entry.id,
      text: active.entry.text,
      seq: active.entry.seq,
    };
    this.restoreEntryAtFifoPosition(sessionId, cleanEntry);
    if (this.isForegroundReady(sessionId, s.attached, s.loaded)) {
      this.sink?.removeItems([active.bubbleId]);
    }
    if (opts?.recoveryRace) {
      // F-1 恢复竞态：服务端旧轮仍在运行（或探针尚未落定），本地只标记运行态继续观察
      s.running = true;
      msg.info(
        `消息未发送成功，已退回待处理队列（原因：${reason}）；等当前轮结束后自动继续`,
      );
    } else {
      s.running = false;
      s.paused = true;
      msg.warning(
        `消息未发送成功，已退回待处理队列并暂停自动发送（原因：${reason}）；可点「恢复队列」重试`,
      );
    }
    persist(sessionId, s.items);
    this.notify();
  }

  private static readonly MAX_EVENT_PAGES = 100;
  private static readonly EVENT_PAGE_LIMIT = 1000;

  /**
   * ③增量最大 ordinal 水位（缓存本会话已知最大 ordinal 作游标起点）：
   * 后端 GET /events 游标为严格 ordinal > cursor（transcript/lib.rs read gt(after_ordinal)），
   * 故 cursor=已知最大 ordinal 增量拉新行既不重也不漏；游标按页内实际最大 ordinal 推进
   * （兼兼容 mock nextCursor 形态）。超 100 页未拉全返回 complete=false 标记水位不完整。
   */
  private async queryMaxOrdinal(
    sessionId: string,
  ): Promise<{ ordinal: number; complete: boolean }> {
    const s = this.slot(sessionId);
    const limit = SteerQueueRegistry.EVENT_PAGE_LIMIT;
    let cursor = s.knownMaxOrdinal ?? 0;
    if (s.knownMaxOrdinal === null) s.knownMaxOrdinal = 0;
    let maxOrd = s.knownMaxOrdinal;
    for (let page = 0; page < SteerQueueRegistry.MAX_EVENT_PAGES; page += 1) {
      const prevCursor = cursor;
      const res = await this.client.httpFetch<{
        items?: Array<{ ordinal?: number | bigint | string | null }>;
        nextCursor?: string | null;
      }>(`/api/sessions/${sessionId}/events?cursor=${cursor}&limit=${limit}`);
      const items = Array.isArray(res?.items) ? res.items : [];
      for (const ev of items) {
        const n = Number(ev?.ordinal ?? 0);
        if (Number.isFinite(n) && n > maxOrd) maxOrd = n;
      }
      s.knownMaxOrdinal = maxOrd;
      const next = res?.nextCursor ?? '';
      // 计算本页相对游标的新增最大 ordinal 决定推进/终止
      let pageMax = prevCursor;
      for (const ev of items) {
        const n = Number(ev?.ordinal ?? 0);
        if (Number.isFinite(n) && n > pageMax) pageMax = n;
      }
      if (items.length < limit || !next || pageMax <= prevCursor) {
        return { ordinal: maxOrd, complete: true };
      }
      cursor = pageMax;
    }
    // 超页数上限未拉到末尾：水位不完整（已知部分缓存仍推进更新）
    return { ordinal: maxOrd, complete: false };
  }

  /**
   * ②按 ordinal 水位核实本轮 user turn 是否已落库：存在 kind=message、role=1、
   * ordinal > watermark 且文本匹配的行才算 true（旧同文消息 ordinal<=水位绝不误配；
   * 后续插入其它 user 行也不影响匹配）。
   * 返回 false=已翻到末页确认未落库；null=查询失败或超分页上限未拉全（未知）。
   */
  private async isUserTurnPersisted(
    sessionId: string,
    text: string,
    watermark: number,
  ): Promise<boolean | null> {
    const target = text.trim();
    if (!target) return false;
    const limit = SteerQueueRegistry.EVENT_PAGE_LIMIT;
    try {
      // 直接从 cursor=watermark 增量查（服务端 ordinal > cursor 严格大于）——只拉水位后新行
      let cursor = watermark;
      let reachedEnd = false;
      for (let page = 0; page < SteerQueueRegistry.MAX_EVENT_PAGES; page += 1) {
        const res = await this.client.httpFetch<{
          items?: Array<{
            ordinal?: number | bigint | string | null;
            kind?: string;
            role?: number | null;
            text?: string | null;
          }>;
          nextCursor?: string | null;
        }>(`/api/sessions/${sessionId}/events?cursor=${cursor}&limit=${limit}`);
        const items = Array.isArray(res?.items) ? res.items : [];
        for (const ev of items) {
          const ord = Number(ev?.ordinal ?? 0);
          if (
            ev &&
            ev.kind === 'message' &&
            ev.role === 1 &&
            Number.isFinite(ord) &&
            ord > watermark &&
            typeof ev.text === 'string' &&
            ev.text.trim() === target
          ) {
            return true;
          }
        }
        const next = res?.nextCursor ?? '';
        let pageMax = Number(cursor) || 0;
        for (const ev of items) {
          const n = Number(ev?.ordinal ?? 0);
          if (Number.isFinite(n) && n > pageMax) pageMax = n;
        }
        if (items.length < limit || !next || pageMax <= (Number(cursor) || 0)) {
          reachedEnd = true;
          break;
        }
        cursor = pageMax;
      }
      return reachedEnd ? false : null;
    } catch {
      return null;
    }
  }

  /**
   * 未发出 run_started 即失败/干净 EOF 的早退收口（流内 run_error、干净 EOF 无终态共用）：
   * 先投递已知 run_error 帧（如有）保持与回放一致，再按派发前 ordinal 水位核实 user turn：
   *  - false（确认未落库）：回收乐观用户泡退回队列（带水位，重试前仍复核再发原文）；
   *  - true（确认已落库）：保留用户泡与错误条（与回放一致），条目带水位退回队列，
   *    恢复时经复核后只跑空文本轮不重注入；
   *  - null（查询失败/分页未拉全）：保守不吞原文——保留用户泡并把原文留在队列，
   *    恢复时必须先按水位复核成功才发（查不到才发原文，查到才跑空轮）。
   */
  private requeueUnstartedWithHistoryCheck(
    sessionId: string,
    active: ActiveQueueRun,
    reason: string,
    evToPush?: SseEvent,
  ): void {
    if (active.settling) return;
    active.settling = true;
    const s = this.slot(sessionId);
    s.activeQueueRun = null;
    s.running = false;
    s.busy = false;
    s.sseApprovalPending = false;
    s.paused = true;
    if (evToPush && this.isForegroundReady(sessionId, s.attached, s.loaded)) {
      this.sink?.pushEvent(evToPush);
    }
    this.notify();

    void this.isUserTurnPersisted(sessionId, active.entry.text, active.watermark)
      .then((persisted) => {
        const requeued: QueueItem = {
          id: active.entry.id,
          text: active.entry.text,
          seq: active.entry.seq,
          watermark: active.watermark,
        };
        this.restoreEntryAtFifoPosition(sessionId, requeued);
        if (persisted === false) {
          if (this.isForegroundReady(sessionId, s.attached, s.loaded)) {
            this.sink?.removeItems([active.bubbleId]);
          }
          msg.warning(
            `消息未发送成功，已退回待处理队列并暂停自动发送（原因：${reason}）；可点「恢复队列」重试`,
          );
        } else if (persisted === true) {
          msg.warning(
            `用户消息已写入会话记录（继续不会重复发送原文）：${reason}；已暂停自动发送，可点「恢复队列」继续`,
          );
        } else {
          // null 保守路径：绝不发空轮盲恢复，原文在泡与队列中双份保留，恢复前必先按水位核实
          msg.warning(
            `未确认用户消息是否落库（${reason}），原文已保留在待处理队列；已暂停自动发送，点「恢复队列」复核历史后再发`,
          );
        }
        persist(sessionId, s.items);
        this.notify();
      })
      .catch(() => {
        // 永不 reject（零 unhandled）
      });
  }

  private dispatchNext(sessionId: string): void {
    const s = this.slot(sessionId);
    const entry = s.items[0];
    if (!entry) return;

    // ②早退退回项（带 watermark）：恢复前按原 ordinal 水位复核一次——
    // 已落库→只跑空文本恢复轮；确认未落库→发原文；查询失败/未拉全→保留原文不动不发送。
    if (entry.watermark !== undefined) {
      s.checkingPersisted = true;
      this.notify();
      void this.isUserTurnPersisted(sessionId, entry.text, entry.watermark)
        .then((stillPersisted) => {
          s.checkingPersisted = false;
          if (s.items[0]?.id !== entry.id) {
            this.notify();
            return;
          }
          if (stillPersisted === null) {
            s.paused = true;
            msg.warning(
              '历史核对暂不可用，原文已保留在队列中未发送；已暂停自动发送，请稍后点「恢复队列」重试',
            );
            this.notify();
            return;
          }
          s.items = s.items.slice(1);
          persist(sessionId, s.items);
          this.launchQueueRun(sessionId, entry, stillPersisted);
          this.notify();
        })
        .catch(() => {
          s.checkingPersisted = false;
          s.paused = true;
          this.notify();
        });
      return;
    }

    s.items = s.items.slice(1);
    persist(sessionId, s.items);
    s.paused = false;
    this.launchQueueRun(sessionId, entry, false);
  }

  private launchQueueRun(sessionId: string, entry: QueueItem, resumeOnly: boolean): void {
    const s = this.slot(sessionId);
    const token = ++this.tokenCounter;
    const abort = new AbortController();
    const active: ActiveQueueRun = {
      entry,
      token,
      abort,
      bubbleId: `queue-user-${entry.id}-${token}`,
      sawRunStarted: false,
      startEvent: null,
      pendingLog: [],
      watermark: 0,
      presentedGen: s.loaded && this.foregroundSid === sessionId && s.attached ? s.generation : 0,
      resumeOnly,
      settling: false,
    };
    s.activeQueueRun = active;
    s.paused = false;
    if (
      !resumeOnly &&
      this.foregroundSid === sessionId &&
      s.attached &&
      s.loaded &&
      this.sink
    ) {
      this.sink.addOptimisticUser(entry.text, active.bubbleId);
    }
    this.notify();

    const isCurrent = () => s.activeQueueRun === active && !active.settling;
    const isViewingReady = () =>
      this.foregroundSid === sessionId && s.attached && s.loaded && this.sink !== null;

    const body = {
      messages: [{ role: 'user', text: resumeOnly ? '' : entry.text }],
    };

    let requestStarted = false;
    // 先查当前最大 ordinal 作本轮派发水位（尚未发 POST /run 时查失败绝不误当已进流），再开流
    void this.queryMaxOrdinal(sessionId)
      .then((qres) => {
        if (!isCurrent() || abort.signal.aborted) return undefined;
        if (!qres.complete) {
          // ③超页数上限水位不完整：不发 POST /run（不盲发），原文退回队列并暂停
          s.activeQueueRun = null;
          s.running = false;
          s.busy = false;
          s.paused = true;
          this.restoreEntryAtFifoPosition(sessionId, {
            id: active.entry.id,
            text: active.entry.text,
            seq: active.entry.seq,
          });
          if (this.isForegroundReady(sessionId, s.attached, s.loaded)) {
            this.sink?.removeItems([active.bubbleId]);
          }
          msg.warning(
            '历史事件水位拉取超上限未完整，消息未发送；原文已保留在待处理队列并暂停自动发送，可稍后点「恢复队列」重试',
          );
          persist(sessionId, s.items);
          this.notify();
          return undefined;
        }
        active.watermark = qres.ordinal;
        requestStarted = true;
        return this.client.sseFetch(`/api/sessions/${sessionId}/run`, {
          json: body,
          signal: abort.signal,
          onEvent: (ev: SseEvent) => {
            if (!isCurrent()) return;
            if (ev.type === 'run_started') {
              active.sawRunStarted = true;
              active.startEvent = ev;
              s.running = true;
              s.statusKnown = true;
              s.sseApprovalPending = false;
              if (isViewingReady()) {
                active.presentedGen = s.generation;
                this.sink?.pushEvent(ev);
              }
              this.notify();
              return;
            }
            if (ev.type === 'approval_requested') {
              s.sseApprovalPending = true;
            }
            if (ev.type === 'approval_resolved') {
              s.sseApprovalPending = false;
            }
            // 流内 run_started 前 run_error：按水位历史核实再决定退回方式
            if (ev.type === 'run_error' && !active.sawRunStarted) {
              this.requeueUnstartedWithHistoryCheck(
                sessionId,
                active,
                ev.envelope.message || '服务端未接收',
                ev,
              );
              return;
            }
            if (ev.type === 'run_finished') {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.cancelling = false;
              s.statusKnown = true;
              s.sseApprovalPending = false;
              if (isViewingReady()) this.sink?.pushEvent(ev);
              persist(sessionId, s.items);
              this.notify();
              this.tryAutoDispatch(sessionId);
              return;
            }
            if (ev.type === 'run_interrupted') {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.cancelling = false;
              s.statusKnown = true;
              if (ev.reason === RUN_HELD_REASON) {
                s.sseApprovalPending = true;
              } else {
                s.sseApprovalPending = false;
                s.paused = true;
              }
              if (isViewingReady()) this.sink?.pushEvent(ev);
              this.notify();
              return;
            }
            if (ev.type === 'run_error') {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.cancelling = false;
              s.sseApprovalPending = false;
              s.paused = true;
              if (isViewingReady()) this.sink?.pushEvent(ev);
              msg.warning(
                `本轮执行出错（${ev.envelope.message || '未知错误'}），已暂停自动发送；可点「恢复队列」继续后续排队消息`,
              );
              this.notify();
              return;
            }
            // ②事件到达时不预删任何 delta：原序追加到单一保序日志，衔接时按回放实际内容对齐
            active.pendingLog.push(ev);
            if (isViewingReady()) this.sink?.pushEvent(ev);
            if (ev.type === 'approval_requested' || ev.type === 'approval_resolved') {
              this.notify();
            }
          },
        });
      })
      .then(
        () => {
          // ④队列流干净 EOF 兜底：promise 正常 resolve 但未见任何终态帧即关流
          if (!isCurrent() || abort.signal.aborted) return;
          if (!active.sawRunStarted) {
            this.requeueUnstartedWithHistoryCheck(
              sessionId,
              active,
              '连接提前结束未收到轮次终态',
            );
            return;
          }
          // run_started 后断流 EOF：本条用户消息已在历史中（不二次重发本条文本），
          // 剩余队列清占用后暂停并给恢复入口
          s.activeQueueRun = null;
          s.running = false;
          s.busy = false;
          s.cancelling = false;
          s.sseApprovalPending = false;
          s.paused = true;
          msg.warning(
            '连接提前结束未收到轮次终态：已暂停自动发送（本条消息保留不重发防重复），服务端空闲后可点「恢复队列」继续剩余排队消息',
          );
          persist(sessionId, s.items);
          this.notify();
        },
        (err: unknown) => {
          if (!isCurrent() || abort.signal.aborted) return;
          // 未进流早退（HTTP 拒绝 409/4002 等，或发请求前水位查询失败）——服务端未落用户行
          if (!active.sawRunStarted) {
            if (!requestStarted) {
              // POST /run 未发出（前置水位查询失败）：服务端绝未收到本条 → 直接安全退回
              this.requeueUnacceptedEntry(
                sessionId,
                active,
                `连接建立失败：${errorMessageOf(err)}`,
              );
              return;
            }
            if (active.resumeOnly) {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.paused = true;
              this.restoreEntryAtFifoPosition(sessionId, active.entry);
              msg.warning(
                `恢复轮次未启动成功，原消息已保留在会话记录中（${errorMessageOf(err)}）；已暂停自动发送，可点「恢复队列」重试`,
              );
              persist(sessionId, s.items);
              this.notify();
              return;
            }
            // HTTP 非 2xx 拒绝（409+4002 等）未进流未落用户行 → 安全退回；若已进流后网络 reject
            // 但未见 run_started，后端可能已写 user turn → 走带水位核实防二次写
            if (errorIsHttpStatus(err)) {
              // F-1：恢复探针在途/已确认服务端运行态下的 409 冲突=刷新恢复竞态，不污染 paused
              const recoveryRace = isConflictError(err) && (s.probeRunning || s.restoring);
              this.requeueUnacceptedEntry(sessionId, active, errorMessageOf(err), {
                recoveryRace,
              });
            } else {
              this.requeueUnstartedWithHistoryCheck(
                sessionId,
                active,
                errorMessageOf(err),
              );
            }
            return;
          }
          s.activeQueueRun = null;
          s.running = false;
          s.busy = false;
          s.paused = true;
          msg.warning(
            `流连接中断（原因：${errorMessageOf(err)}），已暂停自动发送；服务端空闲后可点「恢复队列」继续剩余排队消息`,
          );
          this.notify();
        },
      );
  }

  /**
   * 后台会话终态观察流：切走后普通 run 的前台 SSE 已断，经 GET run 查运行态；
   * 运行中则挂 GET run/stream 观察终态帧（仅驱动本队列调度，不进任何 reducer）。
   */
  private startBackgroundWatch(sessionId: string): void {
    const s = this.slot(sessionId);
    if (s.attached || s.watchAbort || s.activeQueueRun || s.items.length === 0) return;
    const ctrl = new AbortController();
    s.watchAbort = ctrl;
    s.restoring = true;
    void (async () => {
      let status: { running: boolean } | null;
      try {
        status = await this.client.httpFetch<{ running: boolean }>(
          `/api/sessions/${sessionId}/run`,
        );
      } catch {
        status = null;
      }
      if (s.watchAbort === ctrl) s.restoring = false;
      if (s.watchAbort !== ctrl) return;
      try {
        const data = await this.client.httpFetch<{ approvals?: unknown }>(
          `/api/sessions/${sessionId}/approvals`,
        );
        if (s.watchAbort !== ctrl) return;
        if (data && Array.isArray(data.approvals)) {
          s.uiApprovalPending = data.approvals.length > 0;
        }
      } catch {
        // 审批探针失败不阻断主流程
      }
      if (s.watchAbort !== ctrl) return;
      s.statusKnown = true;
      s.probeRunning = Boolean(status?.running);
      s.running = Boolean(status?.running);
      if (!s.running) s.cancelling = false;
      this.notify();
      if (!status?.running) {
        s.watchAbort = null;
        this.tryAutoDispatch(sessionId);
        return;
      }
      try {
        await this.client.sseFetch(`/api/sessions/${sessionId}/run/stream`, {
          signal: ctrl.signal,
          onEvent: (ev: SseEvent) => {
            if (s.watchAbort !== ctrl) return;
            if (
              ev.type === 'run_started' ||
              ev.type === 'run_finished' ||
              ev.type === 'run_interrupted' ||
              ev.type === 'run_error' ||
              ev.type === 'approval_requested' ||
              ev.type === 'approval_resolved'
            ) {
              this.handleStreamEvent(sessionId, ev);
            }
          },
        });
      } catch {
        // abort 或网络异常静默：下方清理 watchAbort
      }
      if (s.watchAbort === ctrl) {
        s.watchAbort = null;
        this.notify();
      }
    })().catch(() => {
      if (s.watchAbort === ctrl) s.watchAbort = null;
    });
  }
}

const REGISTRIES = new WeakMap<ApiClient, SteerQueueRegistry>();

export function getSteerQueueRegistry(client: ApiClient): SteerQueueRegistry {
  let reg = REGISTRIES.get(client);
  if (!reg) {
    reg = new SteerQueueRegistry(client);
    REGISTRIES.set(client, reg);
  }
  return reg;
}
