// 收口返工3回归锁（终复审 rereview2 2 必修边界 + 1 增量游标优化）：
// ①停止首探 running:true 有限退避重探 + 终极超时兜底 + 切会话/卸载定时器清理
// ②衔接按回放实际渲染内容对齐去重（stale 快照窗口工具事件不漏字 / 纯文本完结步不重 / 多步保序）
// ③queryMaxOrdinal 增量游标缓存（cursor=已知max 严格 > 拉新页）与超上限不完整水位保守不盲发
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router';
import { useEffect } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiError, type ApiClient } from '@/api/client';
import { msg } from '@/feedback';
import { getSteerQueueRegistry, queueStorageKey } from '@/state/steerQueue';
import type { SseEvent } from '@/api/types';

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

type SseHandler = (e: SseEvent) => void;

interface MockStream {
  path: string;
  json?: unknown;
  onEvent: SseHandler;
  finish: () => void;
}

function sidFromPath(path: string): string {
  const m = /\/api\/sessions\/([^/]+)/.exec(path);
  return m?.[1] ?? '';
}

function qp(path: string, key: string): string | null {
  const m = new RegExp(`[?&]${key}=([^&]*)`).exec(path);
  return m?.[1] !== undefined ? decodeURIComponent(m[1]) : null;
}

function evRow(ordinal: number, kind: string, role: number | null, text: string) {
  return {
    ordinal,
    kind,
    role,
    text,
    createdAt: new Date().toISOString(),
    meta: null,
  };
}

function makeClient() {
  const streams: MockStream[] = [];
  const httpCalls: Array<{ path: string; json?: unknown }> = [];
  const runStatus: Record<string, { running: boolean; runId?: string }> = {};
  const eventItems: Record<string, Array<Record<string, unknown>>> = {};
  const runScript: boolean[] = []; // 非空时每次 GET /run 依次消费（模拟服务端延迟退场）
  const cancelClearsRun = { enabled: true };
  const replayHold = { enabled: false, releases: [] as Array<() => void> };
  const infiniteEvents = { enabled: false };
  const failEvents = { enabled: false };
  const eventsCursors: number[] = []; // 记录 limit=1000 水位查询的 cursor 入参
  // F-1 竞态锁：若抢跑 POST /run 发生即回 409+4002 并计数（证明实现根本没发抢跑 POST）
  const failNextPostRun = { error: undefined as unknown, rejectedCount: 0 };
  // GET /run 响应延迟（模拟刷新恢复探针回包慢于本地 running=false 渲染）
  const runStatusDelayMs = { ms: 0 };

  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    httpCalls.push({ path, json: init?.json });
    const sid = sidFromPath(path);
    if (path.endsWith('/steer')) return { steerId: 'st-1' };
    if (path.endsWith('/cancel')) {
      if (cancelClearsRun.enabled) runStatus[sid] = { running: false };
      return {};
    }
    if (path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) {
      if (runStatusDelayMs.ms > 0) {
        await new Promise<void>((resolve) => setTimeout(resolve, runStatusDelayMs.ms));
      }
      if (runScript.length > 0) return { running: runScript.shift()! };
      return runStatus[sid] ?? { running: false };
    }
    if (path.endsWith('/approvals')) return { approvals: [] };
    if (path.includes('/events')) {
      const limit = Number(qp(path, 'limit') ?? '200') || 200;
      const curRaw = qp(path, 'cursor') ?? '';
      const curNum = Number(curRaw) || 0;
      if (limit === 1000) {
        eventsCursors.push(curNum);
        if (infiniteEvents.enabled) {
          const items = Array.from({ length: 1000 }, (_, i) =>
            evRow(curNum + i + 1, 'message', 2, `历史${i}`),
          );
          return { items, nextCursor: String(curNum + 1000) };
        }
        if (failEvents.enabled) throw new Error('events query failed');
      }
      // limit=200（useSession 回放）：可挂起模拟多页/旧快照读取窗口
      if (limit === 200 && replayHold.enabled) {
        await new Promise<void>((resolve) => replayHold.releases.push(resolve));
      }
      const sorted = [...(eventItems[sid] ?? [])].sort(
        (a, b) => Number(a['ordinal']) - Number(b['ordinal']),
      );
      // 严格 ordinal > cursor（对齐 transcript read 的 gt 语义），分页 limit
      const filtered = sorted.filter((r) => Number(r['ordinal']) > curNum);
      const page = filtered.slice(0, limit);
      const nextCursor = page.length
        ? String(Math.max(...page.map((r) => Number(r['ordinal']))))
        : String(curNum);
      return { items: page, nextCursor };
    }
    if (path.endsWith('/goal')) return {};
    if (path.endsWith('/subagents')) return [];
    if (path.includes('/models')) return [];
    if (/\/api\/sessions\/[^/]+$/.test(path)) return { id: sid, title: `标题-${sid}`, teamId: 't-1' };
    return null;
  });

  const sseFetch = vi.fn(
    (path: string, init: { json?: unknown; signal?: AbortSignal; onEvent: SseHandler }) => {
      const isPostRun = path.endsWith('/run') && init.json !== undefined;
      if (isPostRun && failNextPostRun.error !== undefined) {
        const err = failNextPostRun.error;
        failNextPostRun.error = undefined;
        failNextPostRun.rejectedCount += 1;
        return Promise.reject(err);
      }
      const rec: MockStream = {
        path,
        json: init.json,
        onEvent: (ev: SseEvent) => {
          if (init.signal?.aborted) return;
          init.onEvent(ev);
        },
        finish: () => {},
      };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        rec.finish = () => resolve();
        init.signal?.addEventListener('abort', () => resolve());
      });
    },
  );

  const client = {
    httpFetch,
    sseFetch,
    listProviders: vi.fn(async () => []),
  } as unknown as ApiClient;

  const postRuns = () => streams.filter((s) => s.path.endsWith('/run') && s.json !== undefined);
  const postRunTexts = () =>
    postRuns().map((s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text ?? '');
  const runGetCount = (sid: string) =>
    httpCalls.filter((c) => c.path === `/api/sessions/${sid}/run`).length;

  return {
    client,
    streams,
    httpCalls,
    runStatus,
    eventItems,
    runScript,
    cancelClearsRun,
    replayHold,
    infiniteEvents,
    failEvents,
    eventsCursors,
    failNextPostRun,
    runStatusDelayMs,
    postRuns,
    postRunTexts,
    runGetCount,
  };
}

function renderChatAt(client: ApiClient, initialSid: string) {
  let navigateFn: ((to: string) => void) | null = null;
  function NavCapture() {
    const n = useNavigate();
    useEffect(() => {
      navigateFn = n;
    }, [n]);
    return null;
  }
  render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={[`/sessions/${initialSid}`]}>
        <NavCapture />
        <Routes>
          <Route path="/sessions/:id" element={<ChatPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
  return {
    navigateOnly: async (sid: string) => {
      await act(async () => {
        navigateFn?.(`/sessions/${sid}`);
      });
    },
    switchTo: async (sid: string) => {
      await act(async () => {
        navigateFn?.(`/sessions/${sid}`);
      });
      await waitFor(() => expect(screen.getByText(`标题-${sid}`)).toBeInTheDocument());
    },
  };
}

async function settle(ms = 40): Promise<void> {
  await act(async () => {
    await new Promise((r) => setTimeout(r, ms));
  });
}

function box(): HTMLElement {
  return screen.getByRole('textbox', { name: '消息输入框' });
}

function typeAndEnter(text: string): void {
  fireEvent.change(box(), { target: { value: text } });
  fireEvent.keyDown(box(), { key: 'Enter' });
}

/** 显式切「排队」档（item 331：默认去向=注入当前轮（POST /steer 不入队）——
 *  FIFO 回归语义须显式选「排队」承载；去向菜单=composer-plan-menu-*）。 */
function pickQueuePlan(): void {
  fireEvent.click(screen.getByTestId('composer-plan-menu-trigger'));
  fireEvent.click(screen.getByTestId('composer-plan-menu-item-queue'));
}

async function emitStream(stream: MockStream, ev: SseEvent): Promise<void> {
  await act(async () => {
    stream.onEvent(ev);
  });
}

function nodeBefore(a: Element, b: Element): boolean {
  return (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
}

function queueTexts(): string[] {
  return screen
    .queryAllByTestId('steer-queue-item')
    .map((el) => el.querySelector('.composer-queue-text')?.textContent ?? '');
}

afterEach(async () => {
  vi.useRealTimers();
  cleanup();
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('收口返工3回归锁', () => {
  it('①停止首探 running:true 退避重探：服务端数探后空闲，不点「恢复队列」也能在重探完成后直接发新消息', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    await waitFor(() => expect(screen.getByTestId('composer-stop')).toBeInTheDocument());

    // 前 2 次取消探测 GET /run 回 running:true（服务端尚未移除注册表），第 3 次起回 false
    m.cancelClearsRun.enabled = false;
    m.runScript.push(true, true);
    m.runStatus['s-1'] = { running: false };

    fireEvent.click(screen.getByTestId('composer-stop'));
    // 真实 abort→resolve，从不往已断流投 run_interrupted；也不点任何「恢复队列」按钮
    await waitFor(
      () => expect(getSteerQueueRegistry(m.client).isBusy('s-1')).toBe(false),
      { timeout: 3000 },
    );
    // 轮询重探确实发生了（首探 true 后还有后续 GET /run）
    expect(m.httpCalls.filter((c) => c.path === '/api/sessions/s-1/run').length).toBeGreaterThanOrEqual(4);
    expect(m.postRunTexts()).toEqual(['首轮']);

    // 重探确认 busy/cancelling 已清（不点恢复 isBusy 已 false）；因用户停止的 paused 语义仍在，
    // 新消息先进暂停队列，再点恢复立即 FIFO 发出（非乐观重探若不完成 isBusy 恒 true 前面已超时失败）
    typeAndEnter('重探完成后的新消息');
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(queueTexts()).toEqual(['重探完成后的新消息']);
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '重探完成后的新消息']));
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
  });

  it('①取消重探定时器在切会话与卸载时清理：切走后不再发出旧会话的定时重探 GET 不串会话', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    // 先发首轮再停止（/cancel 不改 runStatus，服务端持续 running:true → 取消重探定时器一直挂）
    typeAndEnter('s-a首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    m.cancelClearsRun.enabled = false;
    m.runStatus['s-a'] = { running: true, runId: 'r1' };
    fireEvent.click(screen.getByTestId('composer-stop'));
    await settle(150); // 首探 true + 至少一次定时重探已发生
    const beforeSwitchCount = m.runGetCount('s-a');

    await nav.switchTo('s-b');
    await settle(30);
    const afterSwitchCount = m.runGetCount('s-a');
    // 切走清理定时器后：再静置超过所有退避间隔（>1.5s 封顶内多个档位）零新增 s-a /run 查询
    await settle(1200);
    expect(m.runGetCount('s-a')).toBe(afterSwitchCount);
    expect(afterSwitchCount).toBeLessThanOrEqual(beforeSwitchCount + 1);

    // 卸载亦清理：回到 s-a（若仍 cancelling 会重启 loop），随后 unmount 不再触发 GET
    await nav.switchTo('s-a');
    cleanup();
    await settle(20);
    const beforeIdle = m.runGetCount('s-a');
    await settle(700);
    expect(m.runGetCount('s-a')).toBe(beforeIdle);
  });

  it('①终极兜底超时：服务端持续 running:true 超过约4s预算也解除本地 busy 锁并 toast 明示暂停恢复方式', async () => {
    vi.useFakeTimers();
    try {
      const warn = vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
      const m = makeClient();
      renderChatAt(m.client, 's-1');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(50);
      });
      // 默认 runStatus false 让首轮普通直发起跑成功，随后服务端卡住未退场
      typeAndEnter('卡住首轮');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(20);
      });
      expect(m.postRuns()).toHaveLength(1);
      const firstPost = m.postRuns()[0]!;
      await emitStream(firstPost, { type: 'run_started', runId: 'r-stuck' });
      m.cancelClearsRun.enabled = false;
      m.runStatus['s-1'] = { running: true, runId: 'r-stuck' };
      expect(getSteerQueueRegistry(m.client).isBusy('s-1')).toBe(true);

      fireEvent.click(screen.getByTestId('composer-stop'));
      // 服务端 run_status 永远 running:true：推进超过 4s 总预算
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4500);
      });
      expect(getSteerQueueRegistry(m.client).isBusy('s-1')).toBe(false);
      expect(warn).toHaveBeenCalled();
      const lastToast = String(warn.mock.calls[warn.mock.calls.length - 1]?.[0]);
      expect(lastToast).toContain('取消收尾等待超时');
      expect(lastToast).toContain('恢复队列');
    } finally {
      vi.useRealTimers();
    }
  });

  it('②a stale 回放快照早于本步落库：快照读取窗口内到达工具事件也不预删 delta，切回后正文不丢且不重复', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('队列任务');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '队列任务']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-q' });
    await nav.switchTo('s-b');

    // 切回 s-a 时挂起回放 GET limit=200：此时读到的是不含本步正文的旧快照，延迟回包
    m.eventItems['s-a'] = [evRow(1, 'message', 1, '队列任务'), evRow(2, 'run_started', null, '')];
    m.replayHold.enabled = true;
    await nav.navigateOnly('s-a');
    await settle(20);

    // 窗口期内：第 1 步正文流完且服务端落库完成、紧接收到工具锚点 SSE（T1<T2<响应回前端）
    await emitStream(qRun, { type: 'text_delta', delta: '步骤一正文' });
    await emitStream(qRun, { type: 'tool_call_started', callId: 'c1', tool: 'shell' });
    await emitStream(qRun, {
      type: 'tool_call_finished',
      callId: 'c1',
      tool: 'shell',
      isError: false,
      summary: 'ok',
      response: {},
    });
    // 释放旧快照（快照里没有「步骤一正文」行！）
    m.replayHold.enabled = false;
    await act(async () => {
      for (const r of m.replayHold.releases.splice(0)) r();
    });
    await settle(50);
    await emitStream(qRun, { type: 'text_delta', delta: '与后续正文' });
    await settle(40);

    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText.split('步骤一正文').length - 1).toBe(1);
    const asst = screen.getAllByTestId('assistant-body');
    expect(asst.map((el) => el.textContent)).toEqual(['步骤一正文', '与后续正文']);
    // 工具与文本按原序：步骤一正文 → 工具卡 → 后续正文
    const toolCard = screen.getByTestId('tool-card');
    expect(nodeBefore(asst[0]!, toolCard)).toBe(true);
    expect(nodeBefore(toolCard, asst[1]!)).toBe(true);
    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
  });

  it('②b 纯文本步已完结落库但未 run_finished（无工具锚点）切回：回放已含正文，衔接对齐只显示一次', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('纯文本轮');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '纯文本轮']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-pt' });
    await emitStream(qRun, { type: 'text_delta', delta: '完整正文' });

    // 模型步完结落库 MESSAGE 行（无工具锚点、无 run_finished），快照已含该正文
    m.eventItems['s-a'] = [
      evRow(1, 'message', 1, '纯文本轮'),
      evRow(2, 'run_started', null, ''),
      evRow(3, 'message', 2, '完整正文'),
    ];
    await nav.switchTo('s-b');
    await nav.switchTo('s-a');
    await settle(50);

    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText.split('完整正文').length - 1).toBe(1);
    expect(screen.getAllByTestId('assistant-body')).toHaveLength(1);
    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
  });

  it('②c 多步已落库+工具交错衔接：步1恰好1次、工具位置不变、步2跨切走前后文本按序拼接', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('交错任务');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '交错任务']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-m' });

    await emitStream(qRun, { type: 'text_delta', delta: '步1正文' });
    await emitStream(qRun, { type: 'tool_call_started', callId: 't1', tool: 'shell' });
    await emitStream(qRun, {
      type: 'tool_call_finished',
      callId: 't1',
      tool: 'shell',
      isError: false,
      summary: 'ok',
      response: {},
    });
    await emitStream(qRun, { type: 'text_delta', delta: '步2前' });
    await nav.switchTo('s-b');
    await emitStream(qRun, { type: 'text_delta', delta: '步2中' });

    m.eventItems['s-a'] = [
      evRow(10, 'message', 1, '交错任务'),
      evRow(11, 'run_started', null, ''),
      evRow(12, 'message', 2, '步1正文'),
      {
        ordinal: 13,
        kind: 'tool_call',
        role: null,
        text: 'shell',
        meta: { callId: 't1', args: '{"command":"ls"}' },
        createdAt: new Date().toISOString(),
      },
      {
        ordinal: 14,
        kind: 'tool_result',
        role: null,
        text: 'shell',
        meta: { callId: 't1', response: {}, isError: false },
        createdAt: new Date().toISOString(),
      },
    ];
    await nav.switchTo('s-a');
    await emitStream(qRun, { type: 'text_delta', delta: '步2后' });
    await settle(50);

    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText.split('步1正文').length - 1).toBe(1);
    const assistantTexts = screen.getAllByTestId('assistant-body').map((el) => el.textContent ?? '');
    expect(assistantTexts).toEqual(['步1正文', '步2前步2中步2后']);
    const asst = screen.getAllByTestId('assistant-body');
    const toolCard = screen.getByTestId('tool-card');
    expect(nodeBefore(asst[0]!, toolCard)).toBe(true);
    expect(nodeBefore(toolCard, asst[1]!)).toBe(true);
  });

  it('③queryMaxOrdinal 增量游标缓存：首次初始化后后续队列轮从已知最大 ordinal 增量拉新页不全量重扫', async () => {
    const m = makeClient();
    // 预置历史 ordinal 1..50（初始回放）
    m.eventItems['s-1'] = Array.from({ length: 50 }, (_, i) =>
      evRow(i + 1, 'message', 2, `历史消息${i + 1}`),
    );
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('第一条队列');
    typeAndEnter('第二条队列');

    m.eventsCursors.length = 0;
    // 第一轮队列派发：首次初始化水位游标 0 → 得最大 ordinal 50
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toContain('第一条队列'));
    expect(m.eventsCursors[0]).toBe(0);

    // 两轮之间历史新落库行 ordinal 51（例如首轮尾部行/系统行）：增量查询只需拉 ordinal>50 的新行
    m.eventItems['s-1']!.push(evRow(51, 'run_finished', null, ''));
    m.eventsCursors.length = 0;
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'rq1' });
    await emitStream(m.postRuns()[1]!, { type: 'run_finished', runId: 'rq1' });
    await waitFor(() => expect(m.postRunTexts()).toContain('第二条队列'));
    // 第二次水位查询首请求游标即 50（而非 0 全表重扫）
    expect(m.eventsCursors[0]).toBe(50);
    expect(m.postRunTexts()).toEqual(['首轮', '第一条队列', '第二条队列']);
  });

  it('③超 100 页未拉全标记水位不完整：不发 POST /run 不盲发、原文退回已暂停队列持久化，恢复入口可再发', async () => {
    const warn = vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('超大历史保护项');
    // 首轮终态触发队首自动派发前开启超上限历史：前置 queryMaxOrdinal 拉不满应保守中止不发 POST
    m.infiniteEvents.enabled = true;
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await settle(80);
    expect(queueTexts()).toEqual(['超大历史保护项']);
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(warn).toHaveBeenCalled();
    const toast = String(warn.mock.calls[warn.mock.calls.length - 1]?.[0]);
    expect(toast).toContain('水位拉取超上限未完整');
    expect(toast).toContain('暂停自动发送');
    expect(toast).toContain('恢复队列');
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    expect(localStorage.getItem('adk.steerQueue.s-1')).toContain('超大历史保护项');

    // 水位恢复可完整拉取后点恢复队列可正常发出
    m.infiniteEvents.enabled = false;
    m.eventItems['s-1'] = [];
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toContain('超大历史保护项'));
  });

  it('终审①超时兜底后空队列回车被已暂停队列拦截：0 次新 POST /run，消息入队且 UI 显示已暂停与恢复入口（恢复入口可用）', async () => {
    vi.useFakeTimers();
    try {
      vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
      const m = makeClient();
      renderChatAt(m.client, 's-1');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(50);
      });

      typeAndEnter('卡住首轮');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(20);
      });
      expect(m.postRuns()).toHaveLength(1);
      await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r-stuck' });
      m.cancelClearsRun.enabled = false;
      m.runStatus['s-1'] = { running: true, runId: 'r-stuck' };

      // 空队列触发 4s 超时兜底 → busy/cancelling 清、paused=true、队列仍为空
      fireEvent.click(screen.getByTestId('composer-stop'));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4500);
      });
      expect(getSteerQueueRegistry(m.client).isBusy('s-1')).toBe(false);
      expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();

      // 此时回车：必须进暂停队列而非直发撞 409
      typeAndEnter('超时后输入的新消息');
      expect(m.postRuns()).toHaveLength(1);
      expect(m.postRunTexts()).toEqual(['卡住首轮']);
      expect(queueTexts()).toEqual(['超时后输入的新消息']);
      expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
      expect(screen.getByTestId('steer-queue-resume')).toBeInTheDocument();

      // 恢复入口可用（服务端空闲后点恢复发出队列项）
      m.runStatus['s-1'] = { running: false };
      fireEvent.click(screen.getByTestId('steer-queue-resume'));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(50);
      });
      expect(m.postRunTexts()).toEqual(['卡住首轮', '超时后输入的新消息']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('终审②回放文本池限定当前轮：历史轮已答过「好的」时，本轮未落库同文「好的」切回不被抵消（列表两个「好的」）', async () => {
    const m = makeClient();
    // 历史已完成旧轮：user「首轮」→ assistant「好的」
    m.eventItems['s-a'] = [evRow(1, 'message', 1, '首轮'), evRow(2, 'message', 2, '好的')];
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByText('好的');
    await settle();

    // 起一轮后排队「队列任务」，首轮终态自动派发队列轮并流式输出未落库的「好的」
    typeAndEnter('临时起跑');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r0' });
    pickQueuePlan();
    typeAndEnter('队列任务');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r0' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['临时起跑', '队列任务']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-qd' });
    await emitStream(qRun, { type: 'text_delta', delta: '好的' });

    await nav.switchTo('s-b');
    // 切回回放快照：含旧轮「好的」回复 + 本轮 user 泡「队列任务」，但不含本轮未落库「好的」
    m.eventItems['s-a'] = [
      evRow(1, 'message', 1, '首轮'),
      evRow(2, 'message', 2, '好的'),
      evRow(3, 'message', 1, '队列任务'),
      evRow(4, 'run_started', null, ''),
    ];
    await nav.switchTo('s-a');
    await settle(60);

    const asstTexts = screen.getAllByTestId('assistant-body').map((el) => el.textContent ?? '');
    expect(asstTexts).toEqual(['好的', '好的']);
    // 第二个「好的」在当前 user 泡「队列任务」之下（DOM 顺序在「队列任务」之后）
    const userBubbles = screen.getAllByTestId('user-bubble');
    const queueUserEl = userBubbles.find((el) => (el.textContent ?? '').includes('队列任务'))!;
    const secondAsstEl = screen.getAllByTestId('assistant-body')[1]!;
    expect(nodeBefore(queueUserEl, secondAsstEl)).toBe(true);
  });


  it('F-1 慢探针 running:true 与陈旧 running=false 竞态：探针未落定/已确认运行态期间不抢跑不撞 409 不入已暂停，原轮终态后按序 FIFO 自动续发', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    vi.spyOn(msg, 'info').mockImplementation(() => undefined);
    const m = makeClient();
    const reg = getSteerQueueRegistry(m.client);
    // 刷新前持久队列 + 服务端原轮仍在跑（run_status.running=true）
    localStorage.setItem(
      queueStorageKey('s-1'),
      JSON.stringify([{ id: 'q1', text: '刷新前排队项', seq: 1 }]),
    );
    m.runStatus['s-1'] = { running: true, runId: 'r-remote' };
    // 探针回包延迟 80ms：复现「GET /run 慢、本地 running=false 渲染先到」时序
    m.runStatusDelayMs.ms = 80;
    // 挂起回放 GET（useSession limit=200）→ useRunRestore 未就绪（不会补 busy=true 掩盖竞态）
    m.replayHold.enabled = true;
    // 抢跑 POST /run 会被 409+4002 打回并计数（证明实现根本没发抢跑 POST）
    m.failNextPostRun.error = new ApiError(
      { code: 4002, message: '会话已有活跃 run', detail: null, traceId: '' },
      409,
    );

    renderChatAt(m.client, 's-1');
    await screen.findByTestId('steer-queue');

    // ①探针未回包期间触发本地 running=false 渲染/派发评估（与 React effect 同一入口）
    reg.setForegroundFlags('s-1', { loaded: true, running: false, approvalPending: false });
    expect(m.postRuns()).toHaveLength(0);
    expect(m.failNextPostRun.rejectedCount).toBe(0);

    // ②探针落定 running=true 后，陈旧 flags.running=false 再到也不得覆盖运行态/不得抢跑
    await settle(150);
    expect(reg.isBusy('s-1')).toBe(true);
    reg.setForegroundFlags('s-1', { loaded: true, running: false, approvalPending: false });
    await settle(20);
    expect(m.postRuns()).toHaveLength(0);
    expect(m.failNextPostRun.rejectedCount).toBe(0);
    expect(reg.isQueuePaused('s-1')).toBe(false);

    // ③放行回放（useRunRestore 依 run_status.running=true 恢复运行态并挂恢复流）→ 原轮终态
    //   run_finished 到达后按序 FIFO 自动续发（不因竞态撞出的 409 卡进已暂停）
    m.replayHold.enabled = false;
    await act(async () => {
      for (const r of m.replayHold.releases.splice(0)) r();
    });
    m.failNextPostRun.error = undefined;
    await waitFor(() =>
      expect(m.streams.some((x) => x.path === '/api/sessions/s-1/run/stream')).toBe(true),
    );
    const restoreStream = m.streams.find((x) => x.path === '/api/sessions/s-1/run/stream')!;
    await emitStream(restoreStream, { type: 'run_finished', runId: 'r-remote' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['刷新前排队项']));
    expect(m.failNextPostRun.rejectedCount).toBe(0);
    expect(reg.isQueuePaused('s-1')).toBe(false);
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
  });
});
