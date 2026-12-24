// 本地消息队列（对齐 Zed MessageQueue / cortex 前端队列纪律：运行中回车只进前端
// 本地队列，不立即调 /steer 中轮注入；当前轮到达真正终态后按 FIFO 逐条作为新一轮
// 发送，一条一轮，上一条新轮到终态才发下一条）。
//
// 设计要点：
// - 按 sessionId 隔离 + localStorage 持久化（key = adk.steerQueue.{sessionId}），
//   切会话不串队列、刷新后队列仍在；条目带唯一 id 可单条删除。
// - 注册表按 ApiClient 实例隔离（WeakMap），每个会话槽位独立跟踪运行占用/审批
//   挂起/暂停/在途队列轮，与 React reducer 生命周期解耦（切会话注册表不丢）。
// - 前台会话（当前正在查看的 sessionId）派发的队列轮：经 ForegroundSink 把显示事件
//   送入当前会话 useRunStream 的合帧/reducer 管线，optimistic 用户气泡先行落位。
// - 后台会话（非当前查看会话）的队列轮/终态观察流：在注册表内部消费 SSE 生命周期，
//   绝不向当前会话 reducer 派发任何事件、不调用 run.start、不动输入框/滚动/路由——
//   因此后台自动派发不会抢当前会话显示态。

import type { ApiClient } from '@/api/client';
import type { SseEvent } from '@/api/types';
import { msg } from '@/feedback';
import { RUN_HELD_REASON } from '@/state/chat';

export interface QueueItem {
  id: string;
  text: string;
  /** 单调递增入队序号：早退重排按原 FIFO 位置归位（回到队首且不被新入队挤后） */
  seq: number;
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
}

interface ActiveQueueRun {
  entry: QueueItem;
  token: number;
  abort: AbortController;
  bubbleId: string;
  sawRunStarted: boolean;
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
  activeQueueRun: ActiveQueueRun | null;
  dispatchScheduled: boolean;
  attached: boolean;
  loaded: boolean;
  watchAbort: AbortController | null;
  probeSeq: number;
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
    activeQueueRun: null,
    dispatchScheduled: false,
    attached: false,
    loaded: false,
    watchAbort: null,
    probeSeq: 0,
  };
}

function isApprovalBlocked(s: SessionSlot): boolean {
  return s.sseApprovalPending || s.uiApprovalPending;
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

  getQueue = (sessionId: string): QueueItem[] => {
    return this.slot(sessionId).items;
  };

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

  /** 会话是否有在途占用（SSE 运行标记 / 本地已发起未终态 / 在途队列轮） */
  isBusy(sessionId: string): boolean {
    const s = this.slot(sessionId);
    return s.running || s.busy || s.activeQueueRun !== null;
  }

  isApprovalPending(sessionId: string): boolean {
    return isApprovalBlocked(this.slot(sessionId));
  }

  enqueue(sessionId: string, text: string): QueueItem {
    const s = this.slot(sessionId);
    this.seqCounter += 1;
    const entry: QueueItem = {
      id: `q-${Date.now().toString(36)}-${this.seqCounter}-${Math.random().toString(36).slice(2, 8)}`,
      text,
      seq: this.seqCounter,
    };
    s.items = [...s.items, entry];
    // 用户主动入队 = 主动交互，解除早退暂停（Zed enqueue 语义）
    s.paused = false;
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

  /** 立即插入当前轮前先从队列摘除（防自动派发重发） */
  takeItem(sessionId: string, id: string): QueueItem | null {
    const item = this.slot(sessionId).items.find((q) => q.id === id) ?? null;
    this.remove(sessionId, id);
    return item;
  }

  noteNormalRunStart(sessionId: string): void {
    const s = this.slot(sessionId);
    s.busy = true;
    s.paused = false;
    this.notify();
  }

  noteNormalRunError(sessionId: string): void {
    const s = this.slot(sessionId);
    s.busy = false;
    s.running = false;
    this.notify();
  }

  /** 本地打断（cancel 中止本地 SSE，run_interrupted 可能不再到达）：按非挂起中断处理 */
  noteLocalCancel(sessionId: string): void {
    this.handleStreamEvent(sessionId, {
      type: 'run_interrupted',
      runId: '',
      reason: '用户取消',
    });
  }

  attachForeground(sessionId: string, sink: ForegroundSink): void {
    const prevSid = this.foregroundSid;
    if (prevSid && prevSid !== sessionId) {
      this.detachForeground(prevSid);
    }
    const s = this.slot(sessionId);
    s.watchAbort?.abort();
    s.watchAbort = null;
    this.foregroundSid = sessionId;
    this.sink = sink;
    s.attached = true;
    this.probeRunStatus(sessionId, true);
    this.tryAutoDispatch(sessionId);
    this.notify();
  }

  detachForeground(sessionId: string): void {
    const s = this.slot(sessionId);
    s.attached = false;
    if (this.foregroundSid === sessionId) {
      this.foregroundSid = null;
      this.sink = null;
    }
    this.notify();
    // 切走后普通 run 的本地 SSE 已被 useRunStream 中止：清本地 busy 占用并交给
    // 后台状态探针（GET run + GET run/stream）接管该会话的终态观察与队列自动派发。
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
    s.loaded = flags.loaded;
    s.uiApprovalPending = flags.approvalPending;
    if (flags.running) {
      s.running = true;
      s.statusKnown = true;
    } else if (s.statusKnown && !s.busy) {
      s.running = false;
    }
    this.tryAutoDispatch(sessionId);
  }

  /**
   * 普通 run 主流 / 刷新恢复流（useRunStream.start / useRunRestore）的 SSE 生命周期旁路：
   * 只更新本会话占用/审批挂起簿记并在真正终态触发一次队列派发，不重复派发显示事件。
   */
  handleStreamEvent(sessionId: string, ev: SseEvent): void {
    const s = this.slot(sessionId);
    switch (ev.type) {
      case 'run_started':
        s.running = true;
        s.busy = true;
        s.statusKnown = true;
        this.notify();
        return;
      case 'approval_requested':
        s.sseApprovalPending = true;
        this.notify();
        return;
      case 'run_finished': {
        const hadLocalStream = s.activeQueueRun !== null;
        s.running = false;
        s.busy = false;
        s.statusKnown = true;
        this.notify();
        if (!hadLocalStream) this.tryAutoDispatch(sessionId);
        return;
      }
      case 'run_interrupted': {
        const hadLocalStream = s.activeQueueRun !== null;
        s.running = false;
        s.busy = false;
        s.statusKnown = true;
        if (ev.reason === RUN_HELD_REASON) s.sseApprovalPending = true;
        this.notify();
        if (!hadLocalStream && ev.reason !== RUN_HELD_REASON) {
          this.tryAutoDispatch(sessionId);
        }
        return;
      }
      case 'run_error':
        s.running = false;
        s.busy = false;
        if (s.activeQueueRun === null) s.paused = true;
        this.notify();
        return;
      default:
        return;
    }
  }

  private probeRunStatus(sessionId: string, forForeground: boolean): void {
    const s = this.slot(sessionId);
    const probeSeq = ++s.probeSeq;
    void Promise.resolve()
      .then(() =>
        this.client.httpFetch<{ running: boolean; runId?: string }>(
          `/api/sessions/${sessionId}/run`,
        ),
      )
      .then(
        (st) => {
          if (s.probeSeq !== probeSeq) return;
          if (forForeground && (this.foregroundSid !== sessionId || !s.attached)) return;
          s.statusKnown = true;
          if (st && typeof st.running === 'boolean') {
            if (st.running) {
              s.running = true;
            } else if (!s.busy && !s.activeQueueRun) {
              s.running = false;
            }
          }
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
        () => {
          // 查询失败不永久卡死队列：按已知簿记放行判定（仍受 busy/approval 守卫）
          if (s.probeSeq !== probeSeq) return;
          s.statusKnown = true;
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
      );
  }

  private canAutoDispatch(sessionId: string, s: SessionSlot): boolean {
    if (s.items.length === 0 || s.paused) return false;
    if (s.activeQueueRun !== null || s.busy || s.running) return false;
    if (isApprovalBlocked(s)) return false;
    if (!s.statusKnown) return false;
    if (s.attached && this.foregroundSid === sessionId) {
      // 前台队列轮在回放 reset 完成前不派发（防 optimistic 气泡/增量被 reset 抹掉）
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

  private requeueAfterEarlyFailure(
    sessionId: string,
    active: ActiveQueueRun,
    reason: string,
  ): void {
    const s = this.slot(sessionId);
    s.activeQueueRun = null;
    s.running = false;
    s.busy = false;
    this.restoreEntryAtFifoPosition(sessionId, active.entry);
    // 暂停自动派发防持续故障空转；用户新入队/切回交互可恢复
    s.paused = true;
    if (this.foregroundSid === sessionId && s.attached && this.sink) {
      this.sink.removeItems([active.bubbleId]);
    }
    msg.warning(`消息未发送成功，已退回待处理队列：${reason}`);
    persist(sessionId, s.items);
    this.notify();
  }

  private dispatchNext(sessionId: string): void {
    const s = this.slot(sessionId);
    const entry = s.items[0];
    if (!entry) return;
    // 出队一条（持久化 + 通知 UI），其余继续留队等待本条新轮终态
    s.items = s.items.slice(1);
    persist(sessionId, s.items);
    s.paused = false;
    const token = ++this.tokenCounter;
    const abort = new AbortController();
    const active: ActiveQueueRun = {
      entry,
      token,
      abort,
      bubbleId: `queue-user-${entry.id}-${token}`,
      sawRunStarted: false,
    };
    s.activeQueueRun = active;
    if (this.foregroundSid === sessionId && s.attached && this.sink) {
      this.sink.addOptimisticUser(entry.text, active.bubbleId);
    }
    this.notify();

    const isCurrent = () => s.activeQueueRun === active;
    const isViewing = () => this.foregroundSid === sessionId && s.attached && this.sink !== null;

    const body = {
      messages: [{ role: 'user', text: entry.text }],
    };

    void Promise.resolve()
      .then(() =>
        this.client.sseFetch(`/api/sessions/${sessionId}/run`, {
          json: body,
          signal: abort.signal,
          onEvent: (ev: SseEvent) => {
            if (!isCurrent()) return;
            if (ev.type === 'run_started') {
              active.sawRunStarted = true;
              s.running = true;
              s.statusKnown = true;
              s.sseApprovalPending = false;
              if (isViewing()) this.sink?.pushEvent(ev);
              this.notify();
              return;
            }
            if (ev.type === 'approval_requested') {
              s.sseApprovalPending = true;
            }
            // 早退错误：RunStarted 之前即失败的 run_error（装配失败/启动即败，
            // service.rs 装配段实证）——临时错误泡不入 reducer，回收用户气泡并退队首
            if (ev.type === 'run_error' && !active.sawRunStarted) {
              this.requeueAfterEarlyFailure(
                sessionId,
                active,
                ev.envelope.message || '服务端未接收',
              );
              return;
            }
            if (ev.type === 'run_finished') {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.statusKnown = true;
              s.sseApprovalPending = false;
              if (isViewing()) this.sink?.pushEvent(ev);
              persist(sessionId, s.items);
              this.notify();
              this.tryAutoDispatch(sessionId);
              return;
            }
            if (ev.type === 'run_interrupted') {
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.statusKnown = true;
              if (ev.reason === RUN_HELD_REASON) s.sseApprovalPending = true;
              else s.sseApprovalPending = false;
              if (isViewing()) this.sink?.pushEvent(ev);
              this.notify();
              if (ev.reason !== RUN_HELD_REASON) this.tryAutoDispatch(sessionId);
              return;
            }
            if (ev.type === 'run_error') {
              // 轮内错误（用户消息已可能执行）：错误条照常展示，剩余队列暂停不盲发
              s.activeQueueRun = null;
              s.running = false;
              s.busy = false;
              s.paused = true;
              if (isViewing()) this.sink?.pushEvent(ev);
              this.notify();
              return;
            }
            // 普通增量/工具等显示事件：仅前台且正在查看本会话时投递；后台会话全部
            // 留在本闭包内消费（服务端照常执行与落库），不碰当前会话显示态。
            if (isViewing()) this.sink?.pushEvent(ev);
            if (ev.type === 'approval_requested') this.notify();
          },
        }),
      )
      .catch((err: unknown) => {
        if (!isCurrent() || abort.signal.aborted) return;
        // HTTP 层早退（如 409+4002 会话冲突、1001 参数拒绝）或请求失败：退回队首
        if (!active.sawRunStarted) {
          this.requeueAfterEarlyFailure(sessionId, active, errorMessageOf(err));
          return;
        }
        s.activeQueueRun = null;
        s.running = false;
        s.busy = false;
        s.paused = true;
        this.notify();
      });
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
    void (async () => {
      let status: { running: boolean } | null;
      try {
        status = await this.client.httpFetch<{ running: boolean }>(
          `/api/sessions/${sessionId}/run`,
        );
      } catch {
        status = null;
      }
      if (s.watchAbort !== ctrl) return;
      // 后台审批挂起核对（审批卡待确认时不自动派发）
      try {
        const data = await this.client.httpFetch<{ approvals?: unknown }>(
          `/api/sessions/${sessionId}/approvals`,
        );
        if (s.watchAbort !== ctrl) return;
        if (data && Array.isArray(data.approvals)) {
          s.uiApprovalPending = data.approvals.length > 0;
        }
      } catch {
        // 审批探针失败不阻断主流程（SSE approval 事件与 sseApprovalPending 仍兜底）
      }
      if (s.watchAbort !== ctrl) return;
      s.statusKnown = true;
      s.running = Boolean(status?.running);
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
            // 仅消费运行状态/审批/终态：显示增量全部忽略（不抢前台显示态）
            if (
              ev.type === 'run_started' ||
              ev.type === 'run_finished' ||
              ev.type === 'run_interrupted' ||
              ev.type === 'run_error' ||
              ev.type === 'approval_requested'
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
      // 兜底吞掉任何意外异常，保证零 unhandled rejection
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
