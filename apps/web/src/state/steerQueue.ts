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
  /** true = 该 user turn 已落库进会话历史：恢复时只跑空文本轮次，不再二次注入原文 */
  persisted?: boolean;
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
        ...(o['persisted'] === true ? { persisted: true } : {}),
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
  startEvent: SseEvent | null;
  /** 本轮全部 text/thinking 增量（reset 后重放一次可完整恢复实时流式文本且不重复） */
  allDeltas: SseEvent[];
  /** 未向当前 reducer 代次投递的非增量/非 run_started 事件（后台期间到达的工具/审批事件） */
  missedExtraLog: SseEvent[];
  /** 已为其投递 run_started/衔接回放的当前 reducer 代次（attach 代次号） */
  presentedGen: number;
  /** 空文本恢复轮（entry.persisted=true）：不重复注入文本、不产新 optimistic 气泡 */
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
    if (s.cancelling || !s.statusKnown) {
      this.probeRunStatus(sessionId, s.attached);
    } else {
      this.tryAutoDispatch(sessionId);
    }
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

  noteNormalRunStart(sessionId: string): void {
    const s = this.slot(sessionId);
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
    this.notify();
    // 探测一次服务端活跃态：若已退场则解除 cancelling（paused 仍保持，须用户显式恢复）
    this.probeRunStatus(sessionId, s.attached);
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
    this.probeRunStatus(sessionId, true);
    this.notify();
  }

  detachForeground(sessionId: string): void {
    const s = this.slot(sessionId);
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
    } else if (s.statusKnown && !s.busy && !s.activeQueueRun) {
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
      const startEv =
        active.startEvent ??
        ({ type: 'run_started', runId: '' } as SseEvent);
      this.sink.pushEvent(startEv);
      const backlog = [...active.allDeltas, ...active.missedExtraLog];
      active.missedExtraLog = [];
      for (const ev of backlog) this.sink.pushEvent(ev);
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
        s.running = true;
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
        const hadLocalStream = s.activeQueueRun !== null;
        s.running = false;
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
        s.running = false;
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
        s.running = false;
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
            } else {
              s.cancelling = false;
              if (!s.busy && !s.activeQueueRun) s.running = false;
            }
          }
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
        () => {
          if (s.probeSeq !== probeSeq) return;
          s.statusKnown = true;
          this.notify();
          this.tryAutoDispatch(sessionId);
        },
      );
  }

  private canAutoDispatch(sessionId: string, s: SessionSlot): boolean {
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

  /** HTTP 未进流早退（服务端未落 user turn）：删 optimistic 泡、退回原队列项（非持久标记） */
  private requeueUnacceptedEntry(
    sessionId: string,
    active: ActiveQueueRun,
    reason: string,
  ): void {
    const s = this.slot(sessionId);
    s.activeQueueRun = null;
    s.running = false;
    s.busy = false;
    s.sseApprovalPending = false;
    const cleanEntry: QueueItem = { id: active.entry.id, text: active.entry.text, seq: active.entry.seq };
    this.restoreEntryAtFifoPosition(sessionId, cleanEntry);
    s.paused = true;
    if (this.foregroundSid === sessionId && s.attached && this.sink) {
      this.sink.removeItems([active.bubbleId]);
    }
    msg.warning(`消息未发送成功，已退回待处理队列：${reason}`);
    persist(sessionId, s.items);
    this.notify();
  }

  /**
   * ⑤核实用户消息是否已写入会话历史（GET /events 找最后一条非空 user 消息比对原文）。
   * 返回 true/false，查询异常返回 null（未知——调用方按保守不二次注入处理）。
   */
  private async isUserTurnPersisted(sessionId: string, text: string): Promise<boolean | null> {
    const target = text.trim();
    if (!target) return false;
    try {
      let cursor = '';
      let lastUserText: string | null = null;
      for (let page = 0; page < 100; page += 1) {
        const res = await this.client.httpFetch<{
          items: Array<{ kind: string; role: number | null; text: string | null }>;
          nextCursor?: string | null;
        }>(`/api/sessions/${sessionId}/events?cursor=${cursor}&limit=200`);
        const items = Array.isArray(res?.items) ? res.items : [];
        for (const ev of items) {
          if (ev && ev.kind === 'message' && ev.role === 1 && typeof ev.text === 'string' && ev.text.trim()) {
            lastUserText = ev.text;
          }
        }
        const next = res?.nextCursor ?? '';
        if (items.length < 200 || !next || next === cursor) break;
        cursor = next;
      }
      return lastUserText !== null && lastUserText.trim() === target;
    } catch {
      return null;
    }
  }

  /**
   * ⑤流内 run_started 前 run_error：后端 B1 已尽力把 user turn 落库。
   * 先投递 run_error 到 reducer（DB 也有 RUN_ERROR 行——实时与刷新回放一致），再查历史：
   *  - 已落库（或查询失败保守按已落库处理）：保留用户泡，条目标记 persisted 退回队列暂停；
   *  - 核实未落库：回收 optimistic 用户泡，普通队列项退回暂停。
   */
  private handleStreamEarlyError(
    sessionId: string,
    active: ActiveQueueRun,
    ev: Extract<SseEvent, { type: 'run_error' }>,
  ): void {
    if (active.settling) return;
    active.settling = true;
    const s = this.slot(sessionId);
    const reason = ev.envelope.message || '服务端未接收';
    if (active.resumeOnly) {
      // 空文本恢复轮失败：不注入原文也不落新泡，条目退回队列暂停（用户泡本就在历史）
      s.activeQueueRun = null;
      s.running = false;
      s.busy = false;
      this.restoreEntryAtFifoPosition(sessionId, { ...active.entry, persisted: true });
      s.paused = true;
      s.sseApprovalPending = false;
      if (this.isForegroundReady(sessionId, s.attached, s.loaded)) {
        this.sink?.pushEvent(ev);
      }
      msg.warning(`恢复轮次未成功，原消息已在会话记录中保留：${reason}`);
      persist(sessionId, s.items);
      this.notify();
      return;
    }

    // 非恢复轮：错误条入 reducer（与回放 run_error 行对齐），用户泡暂保留待历史核实
    if (this.isForegroundReady(sessionId, s.attached, s.loaded)) {
      this.sink?.pushEvent(ev);
    }
    s.activeQueueRun = null;
    s.running = false;
    s.busy = false;
    s.sseApprovalPending = false;
    s.paused = true;
    this.notify();

    void this.isUserTurnPersisted(sessionId, active.entry.text)
      .then((persisted) => {
        if (persisted === false) {
          // 服务端确实未落用户行：回收乐观用户泡并按普通文本项退回
          if (this.foregroundSid === sessionId && s.attached && this.sink) {
            this.sink.removeItems([active.bubbleId]);
          }
          this.restoreEntryAtFifoPosition(sessionId, {
            id: active.entry.id,
            text: active.entry.text,
            seq: active.entry.seq,
          });
          msg.warning(`消息未发送成功，已退回待处理队列：${reason}`);
        } else {
          // 已落库（或查询失败保守不二次注入）：用户泡保留与回放一致，恢复时只跑空文本轮
          this.restoreEntryAtFifoPosition(sessionId, {
            ...active.entry,
            persisted: true,
          });
          msg.warning(
            persisted === true
              ? `本轮未启动成功，用户消息已写入会话记录（继续不会重复发送原文）：${reason}；可点「恢复队列」继续`
              : `本轮未启动成功且历史核对暂不可用，已保留队列项防重复写入：${reason}`,
          );
        }
        persist(sessionId, s.items);
        this.notify();
      })
      .catch(() => {
        // 兜底永不 reject（零 unhandled）
      });
  }

  private dispatchNext(sessionId: string): void {
    const s = this.slot(sessionId);
    const entry = s.items[0];
    if (!entry) return;

    // ⑤已落库条目恢复前复核历史：已落库→只跑空文本恢复轮（不再二次注入原文）；
    // 未落库→普通文本轮；查询失败→保持队列项并暂停提示，绝不盲发原文。
    if (entry.persisted === true) {
      s.checkingPersisted = true;
      this.notify();
      void this.isUserTurnPersisted(sessionId, entry.text)
        .then((stillPersisted) => {
          s.checkingPersisted = false;
          if (s.items[0]?.id !== entry.id) {
            this.notify();
            return;
          }
          if (stillPersisted === null) {
            s.paused = true;
            msg.warning('会话历史核对暂不可用，已保留队列项并暂停自动发送（防重复写入）');
            this.notify();
            return;
          }
          s.items = s.items.slice(1);
          persist(sessionId, s.items);
          if (stillPersisted) {
            this.launchQueueRun(sessionId, entry, true);
          } else {
            this.launchQueueRun(sessionId, entry, false);
          }
          this.notify();
          this.tryAutoDispatch(sessionId);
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
      allDeltas: [],
      missedExtraLog: [],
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

    void Promise.resolve()
      .then(() =>
        this.client.sseFetch(`/api/sessions/${sessionId}/run`, {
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
            // ⑤流内 run_started 前 run_error：先历史核实再决定退回方式（见方法注释）
            if (ev.type === 'run_error' && !active.sawRunStarted) {
              this.handleStreamEarlyError(sessionId, active, ev);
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
                // ①队列自有轮被中断：显式复位审批锁但吸收取消暂停队列，绝不续发下一条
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
              this.notify();
              return;
            }
            // 普通增量/工具事件：增量入全量日志；未 ready（后台/回放 reset 未完成）不直投
            // reducer 防被 reset 抹除，非增量事件另记补投队列（切回 loaded 后一次衔接）。
            if (ev.type === 'text_delta' || ev.type === 'thinking_delta') {
              active.allDeltas.push(ev);
              if (isViewingReady()) this.sink?.pushEvent(ev);
            } else if (isViewingReady()) {
              this.sink?.pushEvent(ev);
            } else {
              active.missedExtraLog.push(ev);
            }
            if (ev.type === 'approval_requested' || ev.type === 'approval_resolved') {
              this.notify();
            }
          },
        }),
      )
      .catch((err: unknown) => {
        if (!isCurrent() || abort.signal.aborted) return;
        // HTTP 层早退（如 409+4002、4101 等未进 2xx 流）：服务端未落用户行
        if (!active.sawRunStarted) {
          if (active.resumeOnly) {
            s.activeQueueRun = null;
            s.running = false;
            s.busy = false;
            s.paused = true;
            this.restoreEntryAtFifoPosition(sessionId, active.entry);
            msg.warning(
              `恢复轮次未启动成功，原消息已保留在会话记录中：${errorMessageOf(err)}`,
            );
            persist(sessionId, s.items);
            this.notify();
          } else {
            this.requeueUnacceptedEntry(sessionId, active, errorMessageOf(err));
          }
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
