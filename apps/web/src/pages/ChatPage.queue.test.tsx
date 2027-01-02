import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router';
import { useEffect } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient, ApiError } from '@/api/client';
import { msg } from '@/feedback';
import { RUN_HELD_REASON } from '@/state/chat';
import { queueStorageKey, type QueueItem } from '@/state/steerQueue';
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

let activeMockRunStatus: Record<string, { running: boolean; runId?: string }> = {};

function makeQueueClient() {
  const streams: MockStream[] = [];
  const httpCalls: Array<{ path: string; json?: unknown }> = [];
  const runStatus: Record<string, { running: boolean; runId?: string }> = {};
  const approvals: Record<string, Array<{ callId: string; tool: string; preview: string }>> = {};
  const eventItems: Record<string, Array<Record<string, unknown>>> = {};
  const failNext = { error: undefined as unknown };
  const steerError = { error: undefined as unknown };
  const eventsHold: { enabled: boolean; releases: Array<() => void> } = {
    enabled: false,
    releases: [],
  };

  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    httpCalls.push({ path, json: init?.json });
    const sid = sidFromPath(path);
    if (path.endsWith('/steer')) {
      if (steerError.error !== undefined) throw steerError.error;
      return { steerId: 'st-1' };
    }
    if (path.endsWith('/cancel') || path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) return runStatus[sid] ?? { running: false };
    if (path.endsWith('/approvals')) return { approvals: approvals[sid] ?? [] };
    if (path.includes('/events')) {
      if (eventsHold.enabled) {
        await new Promise<void>((resolve) => eventsHold.releases.push(resolve));
      }
      return { items: eventItems[sid] ?? [], nextCursor: null };
    }
    if (path.endsWith('/goal')) return {};
    if (path.endsWith('/subagents')) return [];
    if (path.includes('/models')) return [];
    if (/\/api\/sessions\/[^/]+$/.test(path))
      return { id: sid, title: `标题-${sid}`, teamId: 't-1' };
    return null;
  });

  const sseFetch = vi.fn(
    (path: string, init: { json?: unknown; signal?: AbortSignal; onEvent: SseHandler }) => {
      const isPostRun = path.endsWith('/run') && init.json !== undefined;
      if (isPostRun && failNext.error !== undefined) {
        const err = failNext.error;
        failNext.error = undefined;
        return Promise.reject(err);
      }
      const rec: MockStream = {
        path,
        json: init.json,
        onEvent: init.onEvent,
        finish: () => {},
      };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        rec.finish = resolve;
        init.signal?.addEventListener('abort', () => resolve());
      });
    },
  );

  activeMockRunStatus = runStatus;
  // 会话附件抽屉（评审 F-1 队列通道刷新用例）数据面：默认空页
  const listSessionAttachments = vi.fn(async () => ({ items: [], nextCursor: null }));
  const client = {
    httpFetch,
    sseFetch,
    listProviders: vi.fn(async () => []),
    listSessionAttachments,
  } as unknown as ApiClient;

  const postRuns = () => streams.filter((s) => s.path.endsWith('/run') && s.json !== undefined);
  const postRunTexts = () =>
    postRuns().map(
      (s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text ?? '',
    );
  const steerCalls = () => httpCalls.filter((c) => c.path.endsWith('/steer'));

  return {
    client,
    streams,
    httpCalls,
    runStatus,
    approvals,
    eventItems,
    failNext,
    steerError,
    eventsHold,
    postRuns,
    postRunTexts,
    steerCalls,
    listSessionAttachments,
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

async function settle(ms = 30): Promise<void> {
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

/** 显式切「排队」档（item 331：默认去向=注入当前轮（POST /steer 不入队）——本
 *  文件回归的 FIFO 队列语义须显式选「排队」承载；去向菜单=composer-plan-menu-*）。 */
function pickQueuePlan(): void {
  fireEvent.click(screen.getByTestId('composer-plan-menu-trigger'));
  fireEvent.click(screen.getByTestId('composer-plan-menu-item-queue'));
}

async function emitStream(stream: MockStream, ev: SseEvent): Promise<void> {
  // 模拟服务端 RunRegistry：run_started 登记活跃，三终态帧到达即从注册表摘除
  const sid = sidFromPath(stream.path);
  if (ev.type === 'run_started') activeMockRunStatus[sid] = { running: true, runId: ev.runId };
  if (ev.type === 'run_finished' || ev.type === 'run_error' || ev.type === 'run_interrupted') {
    activeMockRunStatus[sid] = { running: false };
  }
  await act(async () => {
    stream.onEvent(ev);
  });
}

function queueTexts(): string[] {
  return screen
    .queryAllByTestId('steer-queue-item')
    .map((el) => el.querySelector('.composer-queue-text')?.textContent ?? '');
}

function hasUserBubble(text: string): boolean {
  return screen.getAllByTestId('user-bubble').some((el) => (el.textContent ?? '').includes(text));
}

function userBubbleCount(text: string): number {
  return screen.getAllByTestId('user-bubble').filter((el) => (el.textContent ?? '').includes(text))
    .length;
}

afterEach(async () => {
  cleanup();
  // 冲掉卸载后排队的微任务，防后台探针迟到写 localStorage 串到下一用例
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('ChatPage 本地消息队列（steer 改真实 FIFO 排队语义）', () => {
  it('FIFO 逐条：运行中回车入本地队列不调 /steer，两轮终态逐条发出不一次排干，各成独立 user bubble', async () => {
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    await waitFor(() => expect(screen.getByRole('button', { name: '打断' })).toBeInTheDocument());

    pickQueuePlan();
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    expect(queueTexts()).toEqual(['排队A', '排队B']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain(
      '待处理 2 条（下轮自动处理）',
    );
    expect(m.postRuns()).toHaveLength(1);
    expect(m.steerCalls()).toHaveLength(0);
    expect(hasUserBubble('排队A')).toBe(false);

    // 第一轮终态：只发队首 A
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '排队A']));
    expect(queueTexts()).toEqual(['排队B']);
    expect(userBubbleCount('排队A')).toBe(1);

    // 第二轮非终态：B 绝不提前发出
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'r2' });
    await emitStream(m.postRuns()[1]!, { type: 'text_delta', delta: 'A回答中' });
    await settle();
    expect(m.postRuns()).toHaveLength(2);

    // 第二轮终态：才发 B
    await emitStream(m.postRuns()[1]!, { type: 'run_finished', runId: 'r2' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '排队A', '排队B']));
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
    expect(userBubbleCount('排队A')).toBe(1);
    expect(userBubbleCount('排队B')).toBe(1);
  });

  it('切换会话隔离：两 sessionId 队列互不串，UI 只显示当前会话队列且 localStorage 分键', async () => {
    const m = makeQueueClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('A首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'ra' });
    m.runStatus['s-a'] = { running: true, runId: 'ra' };
    pickQueuePlan();
    typeAndEnter('A待办1');
    typeAndEnter('A待办2');
    expect(queueTexts()).toEqual(['A待办1', 'A待办2']);

    await nav.switchTo('s-b');
    expect(queueTexts()).toEqual([]);
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();

    typeAndEnter('B首轮');
    await waitFor(() => expect(m.postRunTexts()).toContain('B首轮'));
    const bRun = m.postRuns().find((p) => JSON.stringify(p.json).includes('B首轮'))!;
    await emitStream(bRun, { type: 'run_started', runId: 'rb' });
    typeAndEnter('B待办1');
    expect(queueTexts()).toEqual(['B待办1']);

    await nav.switchTo('s-a');
    await waitFor(() => expect(queueTexts()).toEqual(['A待办1', 'A待办2']));
    expect(queueTexts()).not.toContain('B待办1');

    const aSaved = JSON.parse(localStorage.getItem(queueStorageKey('s-a')) ?? '[]') as QueueItem[];
    const bSaved = JSON.parse(localStorage.getItem(queueStorageKey('s-b')) ?? '[]') as QueueItem[];
    expect(aSaved.map((q) => q.text)).toEqual(['A待办1', 'A待办2']);
    expect(bSaved.map((q) => q.text)).toEqual(['B待办1']);
    expect(new Set([...aSaved, ...bSaved].map((q) => q.id)).size).toBe(3);
  });

  it('终态驱动派发：非终态 SSE（正文/工具/思考/steer_accepted）一律不触发派发', async () => {
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('仅终态后发');

    await emitStream(m.postRuns()[0]!, { type: 'thinking_delta', delta: '想' });
    await emitStream(m.postRuns()[0]!, { type: 'tool_call_started', callId: 'c1', tool: 'shell' });
    await emitStream(m.postRuns()[0]!, { type: 'text_delta', delta: '字' });
    await emitStream(m.postRuns()[0]!, { type: 'steer_accepted', note: 'steer x 已注入' });
    await settle();
    expect(m.postRuns()).toHaveLength(1);
    expect(queueTexts()).toEqual(['仅终态后发']);

    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '仅终态后发']));
  });

  it('⑤流内 run_error 早退已落库核实：保留用户泡与错误条与回放一致，恢复队列只发空文本轮不二次注入原文', async () => {
    const warn = vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('早退消息');
    typeAndEnter('后一条');

    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '早退消息']));
    expect(hasUserBubble('早退消息')).toBe(true);

    // 后端 service.rs:253 B1 已把 user turn 落库，随后才 emit RunError（未发 run_started）
    m.eventItems['s-1'] = [
      {
        ordinal: 10,
        kind: 'message',
        role: 1,
        text: '早退消息',
        createdAt: new Date().toISOString(),
      },
      {
        ordinal: 11,
        kind: 'run_error',
        role: null,
        text: '模型未配置',
        createdAt: new Date().toISOString(),
      },
    ];
    await emitStream(m.postRuns()[1]!, {
      type: 'run_error',
      runId: 'r2',
      envelope: { code: 4301, message: '模型未配置', detail: null, traceId: 't' },
    });
    await settle(50);

    // 实时视图：用户泡保留（与刷新回放一致）、错误条呈现、队列已暂停退回队首
    expect(userBubbleCount('早退消息')).toBe(1);
    expect(screen.getByTestId('message-list').textContent).toContain('模型未配置');
    expect(queueTexts()).toEqual(['早退消息', '后一条']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    expect(String(warn.mock.calls[0]?.[0])).toContain('已写入会话记录');
    // 暂停不自动重发
    expect(m.postRuns()).toHaveLength(2);
    const saved = JSON.parse(localStorage.getItem(queueStorageKey('s-1')) ?? '[]') as QueueItem[];
    expect(saved[0]).toMatchObject({ text: '早退消息' });
    expect(typeof saved[0]?.watermark).toBe('number');

    // 点「恢复队列」：只发空文本恢复轮（不二次注入原文），不新增用户泡
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRuns()).toHaveLength(3));
    expect(m.postRunTexts()).toEqual(['首轮', '早退消息', '']);
    await settle(30);
    expect(userBubbleCount('早退消息')).toBe(1);
    // 已落库条目不阻塞后续：上一条恢复轮终态后才继续下一条
    expect(m.postRuns()).toHaveLength(3);
  });

  it('⑤流内 run_error 早退核实未落库：回收乐观泡退回普通队列项，恢复后仍按原文发送不丢', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('未落库消息');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '未落库消息']));

    // B1 兜底落库也失败的极端情况：历史里查不到该 user 行
    m.eventItems['s-1'] = [];
    await emitStream(m.postRuns()[1]!, {
      type: 'run_error',
      runId: 'r2',
      envelope: { code: 4301, message: '装配异常', detail: null, traceId: 't' },
    });
    await waitFor(() => expect(userBubbleCount('未落库消息')).toBe(0));
    await settle();
    expect(queueTexts()).toEqual(['未落库消息']);

    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '未落库消息', '未落库消息']));
  });

  it('早退重排无孤儿（POST /run HTTP 拒绝 409+4002）：重排队首 + 无孤儿泡 + toast', async () => {
    const warn = vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('冲突排队消息');

    m.failNext.error = new ApiError(
      { code: 4002, message: '会话已有活跃 run', detail: null, traceId: 't' },
      409,
    );
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(warn).toHaveBeenCalledTimes(1));
    await settle();

    expect(queueTexts()).toEqual(['冲突排队消息']);
    expect(m.postRuns()).toHaveLength(1);
    expect(userBubbleCount('冲突排队消息')).toBe(0);
    expect(String(warn.mock.calls[0]?.[0])).toContain('会话已有活跃 run');
  });

  it('注入当前轮成功路径：点击调 POST /steer 成功后出队防重发（不打断 run）', async () => {
    const info = vi.spyOn(msg, 'info').mockImplementation(() => undefined);
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('注入这条');
    typeAndEnter('继续排队这条');

    const nowBtns = screen.getAllByTestId('steer-queue-insert-now');
    expect(nowBtns[0]?.textContent).toBe('注入当前轮（不打断运行）');
    expect(nowBtns[0]?.getAttribute('title')).not.toContain('打断当前思路');
    fireEvent.click(nowBtns[0]!);

    await waitFor(() => expect(m.steerCalls()).toHaveLength(1));
    expect(m.steerCalls()[0]?.path).toBe('/api/sessions/s-1/steer');
    expect(m.steerCalls()[0]?.json).toEqual({ content: '注入这条', attachments: [] });
    await waitFor(() => expect(queueTexts()).toEqual(['继续排队这条']));
    expect(info).toHaveBeenCalledWith('已注入当前轮（不打断运行）');

    // 后续终态自动派发不会重发已注入条目
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '继续排队这条']));
  });

  it('刷新 run_status 恢复：运行中→队列保留且回车继续排队不即发；非运行→持久队列自动即发', async () => {
    // 运行中分支
    const m1 = makeQueueClient();
    localStorage.setItem(
      queueStorageKey('s-run'),
      JSON.stringify([{ id: 'p1', text: '刷新前已排队', seq: 1 }]),
    );
    m1.runStatus['s-run'] = { running: true, runId: 'r-remote' };
    renderChatAt(m1.client, 's-run');
    await screen.findByText('刷新前已排队');
    await waitFor(() => expect(screen.getByRole('button', { name: '打断' })).toBeInTheDocument());
    await settle();
    expect(m1.postRuns()).toHaveLength(0);
    pickQueuePlan();
    typeAndEnter('运行中再追加');
    expect(queueTexts()).toEqual(['刷新前已排队', '运行中再追加']);
    expect(m1.postRuns()).toHaveLength(0);
    cleanup();

    // 非运行分支（服务端已空闲）：挂载恢复后队首自动派发
    await settle();
    const m2 = makeQueueClient();
    localStorage.setItem(
      queueStorageKey('s-idle'),
      JSON.stringify([{ id: 'p2', text: '空闲恢复即发', seq: 1 }]),
    );
    m2.runStatus['s-idle'] = { running: false };
    renderChatAt(m2.client, 's-idle');
    await waitFor(() => expect(m2.postRunTexts()).toEqual(['空闲恢复即发']));
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
    expect(hasUserBubble('空闲恢复即发')).toBe(true);

    // 上一条队列新轮先走到终态（回到真正空闲）→ 随后新回车即发不进队列
    await emitStream(m2.postRuns()[0]!, { type: 'run_finished', runId: 'rq1' });
    await settle();
    typeAndEnter('空闲新提问');
    await waitFor(() => expect(m2.postRunTexts()).toEqual(['空闲恢复即发', '空闲新提问']));
  });

  it('审批卡待确认不自动派发：挂起收尾保持挂起，非真正轮次终态不自动发出', async () => {
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('等审批后再发');

    await emitStream(m.postRuns()[0]!, {
      type: 'approval_requested',
      runId: 'r1',
      functionCallId: 'fc-1',
      tool: 'shell',
      preview: 'rm -rf tmp',
      suggestions: [],
    });
    await emitStream(m.postRuns()[0]!, {
      type: 'run_interrupted',
      runId: 'r1',
      reason: RUN_HELD_REASON,
    });
    await settle(50);

    // running 已落 false，但审批挂起——队列不得自动发出
    expect(m.postRuns()).toHaveLength(1);
    expect(queueTexts()).toEqual(['等审批后再发']);
  });

  it('审批恢复列表待确认不派发：run_status 非运行但等待表有审批项时队列仍挂起', async () => {
    const m = makeQueueClient();
    localStorage.setItem(
      queueStorageKey('s-appr'),
      JSON.stringify([{ id: 'pa', text: '等待审批排空', seq: 1 }]),
    );
    m.runStatus['s-appr'] = { running: false };
    m.approvals['s-appr'] = [{ callId: 'fc-9', tool: 'shell', preview: 'ls' }];
    renderChatAt(m.client, 's-appr');
    await waitFor(() =>
      expect(screen.getByTestId('steer-queue')).toHaveTextContent('等待审批排空'),
    );
    await settle(50);
    expect(m.postRuns()).toHaveLength(0);
  });

  it('后台会话自动派发不抢当前会话显示态：不改输入草稿/滚动/消息流，且按自身终态逐条推进', async () => {
    const m = makeQueueClient();
    const nav = renderChatAt(m.client, 's-bg');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('bg首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r-bg1' });
    m.runStatus['s-bg'] = { running: true, runId: 'r-bg1' };
    pickQueuePlan();
    typeAndEnter('bg排队1');
    typeAndEnter('bg排队2');
    expect(queueTexts()).toEqual(['bg排队1', 'bg排队2']);

    // 切到前台会话 s-fg 并跑前台流
    await nav.switchTo('s-fg');
    typeAndEnter('fg首轮');
    await waitFor(() => expect(m.postRunTexts()).toContain('fg首轮'));
    const fgRun = m.postRuns().find((p) => JSON.stringify(p.json).includes('fg首轮'))!;
    await emitStream(fgRun, { type: 'run_started', runId: 'r-fg1' });
    await emitStream(fgRun, { type: 'text_delta', delta: '前台正在回答的正文' });
    await waitFor(() =>
      expect(screen.getByTestId('assistant-body')).toHaveTextContent('前台正在回答的正文'),
    );
    // 输入框留草稿（验证后台派发不清输入框）
    fireEvent.change(box(), { target: { value: '前台未发草稿' } });

    // 后台 s-bg 的恢复观察流挂起后，原轮在后台到达终态 → 自动派发 bg排队1
    const bgWatch = m.streams.find((s) => s.path === '/api/sessions/s-bg/run/stream')!;
    expect(bgWatch).toBeDefined();
    await emitStream(bgWatch, { type: 'run_finished', runId: 'r-bg1' });
    await waitFor(() => expect(m.postRunTexts()).toContain('bg排队1'));
    expect(m.postRunTexts()).not.toContain('bg排队2');

    // 后台轮次流式增量与运行标记绝不串进前台视图
    const bgNextRun = m.postRuns().find((p) => JSON.stringify(p.json).includes('bg排队1'))!;
    await emitStream(bgNextRun, { type: 'run_started', runId: 'r-bg2' });
    await emitStream(bgNextRun, { type: 'text_delta', delta: '后台偷偷串台的正文' });
    await settle();

    expect(screen.getByTestId('message-list').textContent).not.toContain('bg排队1');
    expect(screen.getByTestId('message-list').textContent).not.toContain('后台偷偷串台的正文');
    expect(screen.getByTestId('message-list').textContent).toContain('前台正在回答的正文');
    expect((box() as HTMLTextAreaElement).value).toBe('前台未发草稿');
    // 前台仍在运行（输入框占位仍为运行中文案），未被后台状态覆盖成 idle
    expect((box() as HTMLTextAreaElement).placeholder).toBe('输入将注入当前轮');

    // 后台 bg排队1 到终态后再发 bg排队2（后台 FIFO 自身推进）
    await emitStream(bgNextRun, { type: 'run_finished', runId: 'r-bg2' });
    await waitFor(() => expect(m.postRunTexts()).toContain('bg排队2'));
    expect((box() as HTMLTextAreaElement).value).toBe('前台未发草稿');
    expect(screen.getByTestId('message-list').textContent).not.toContain('bg排队2');
  });

  it('队列 localStorage 持久化跨实例重载保留 + 单条删除持久生效', async () => {
    const m = makeQueueClient();
    renderChatAt(m.client, 's-p');
    await screen.findByTestId('composer');
    await settle();
    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'rp' });
    pickQueuePlan();
    typeAndEnter('持久化第一条');
    expect(queueTexts()).toEqual(['持久化第一条']);
    typeAndEnter('持久化第二条');
    expect(queueTexts()).toEqual(['持久化第一条', '持久化第二条']);

    fireEvent.click(screen.getByRole('button', { name: '移除待处理 持久化第一条' }));
    expect(queueTexts()).toEqual(['持久化第二条']);
    cleanup();
    await settle();

    const m2 = makeQueueClient();
    m2.runStatus['s-p'] = { running: true, runId: 'r-other' };
    renderChatAt(m2.client, 's-p');
    await screen.findByTestId('steer-queue');
    await waitFor(() => expect(queueTexts()).toEqual(['持久化第二条']));
  });
});

// item 324 评审 F-1：会话附件抽屉的刷新信号此前只挂主通道 onLifecycleEvent；
// 队列通道（steerQueue sink.pushEvent → useRunStream.pushEvent 只走 handleRunEvent）
// 漏触达。判别用例：队列跑出的 run 产 artifact_created / run_finished 同样重拉抽屉。
describe('ChatPage 会话附件抽屉刷新（评审 F-1：队列 sink 通道）', () => {
  it('队列 run 经 sink 通道 emit artifact_created / run_finished → 抽屉重拉（对照主通道用例）', async () => {
    const m = makeQueueClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('排队A');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    // 主通道终态后队列自动派发第二轮（队列通道流，不是 useRunStream.start）
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '排队A']));
    const queueStream = m.postRuns()[1]!;
    await emitStream(queueStream, { type: 'run_started', runId: 'r2' });

    // 打开抽屉（挂载首拉 1 次）
    fireEvent.click(screen.getByTestId('chat-attachments-btn'));
    await waitFor(() => expect(m.listSessionAttachments).toHaveBeenCalledTimes(1));

    // 队列流事件经 queueSink.pushEvent（不回调 onLifecycleEvent）→ 仍须递增刷新
    await emitStream(queueStream, {
      type: 'artifact_created',
      objectKey: 'k/1.png',
      digest: 'd',
      filename: 'f.png',
      mime: 'image/png',
      size: 1,
      fileId: 'fid-1',
    } as unknown as SseEvent);
    await waitFor(() => expect(m.listSessionAttachments).toHaveBeenCalledTimes(2));

    await emitStream(queueStream, { type: 'run_finished', runId: 'r2' });
    await waitFor(() => expect(m.listSessionAttachments).toHaveBeenCalledTimes(3));
  });
});
