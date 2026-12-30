// ChatPage steer 三态提交 + 队列条目编辑回填（subagent-steer 件二）页面级装配
// 测试：三路提交分流各自断言（排队=既有语义回归守护 / 立即注入当前轮 POST /steer
// / 下轮优先直发 promote 队首）、编辑回填（摘条目+原文回填输入框+持久化）、
// 注入失败原文还原、与四档审批快切/模型快切等既有运行中控件并存。断言纪律与
// ChatPage.queue 系一致：中文文案、testid 寻址、中文注释。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router';
import { useEffect } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { ApiClient } from '@/api/client';
import { msg } from '@/feedback';
import { queueStorageKey } from '@/state/steerQueue';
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

function makePlanClient() {
  const streams: MockStream[] = [];
  const httpCalls: Array<{ path: string; json?: unknown }> = [];
  const runStatus: Record<string, { running: boolean; runId?: string }> = {};
  const eventItems: Record<string, Array<Record<string, unknown>>> = {};
  const failNext = { error: undefined as unknown };
  const steerError = { error: undefined as unknown };

  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    httpCalls.push({ path, json: init?.json });
    const sid = sidFromPath(path);
    if (path.endsWith('/steer')) {
      if (steerError.error !== undefined) throw steerError.error;
      return { steerId: 'st-1' };
    }
    if (path.endsWith('/cancel') || path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) return runStatus[sid] ?? { running: false };
    if (path.endsWith('/approvals')) return { approvals: [] };
    if (path.includes('/events')) return { items: eventItems[sid] ?? [], nextCursor: null };
    if (path.endsWith('/health')) {
      return { status: 'ok', version: 'test', capabilities: ['subagent'] };
    }
    if (path.endsWith('/subagents')) return [];
    if (path.endsWith('/goal')) return {};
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
      const rec: MockStream = { path, json: init.json, onEvent: init.onEvent, finish: () => {} };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        rec.finish = resolve;
        init.signal?.addEventListener('abort', () => resolve());
      });
    },
  );

  activeMockRunStatus = runStatus;
  const client = { httpFetch, sseFetch } as unknown as ApiClient;

  const postRuns = () => streams.filter((s) => s.path.endsWith('/run') && s.json !== undefined);
  const postRunTexts = () =>
    postRuns().map(
      (s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text ?? '',
    );
  const steerCalls = () => httpCalls.filter((c) => c.path.endsWith('/steer'));

  return { client, streams, httpCalls, failNext, steerError, postRuns, postRunTexts, steerCalls };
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
      <CapabilitiesProvider client={client}>
        <MemoryRouter initialEntries={[`/sessions/${initialSid}`]}>
          <NavCapture />
          <Routes>
            <Route path="/sessions/:id" element={<ChatPage />} />
          </Routes>
        </MemoryRouter>
      </CapabilitiesProvider>
    </ApiClientProvider>,
  );
  return {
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

function box(): HTMLTextAreaElement {
  return screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
}

function typeAndEnter(text: string): void {
  fireEvent.change(box(), { target: { value: text } });
  fireEvent.keyDown(box(), { key: 'Enter' });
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

afterEach(async () => {
  cleanup();
  // 冲掉卸载后排队的微任务，防后台探针迟到写 localStorage 串到下一用例
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('ChatPage 三态提交（排队/立即注入当前轮/下轮优先直发）', () => {
  it('默认排队回归守护：运行中纯文本提交入队不调 /steer（既有语义零漂移）', async () => {
    const m = makePlanClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });

    // 默认（不点选择器）：排队
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));
    expect(m.steerCalls()).toHaveLength(0);
  });

  it('立即注入当前轮：选择后提交走 POST /steer 不入队，输入框清空', async () => {
    const m = makePlanClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));

    // 切「注入当前轮」再提交：/steer 直达、不入队、草稿清空
    fireEvent.click(screen.getByTestId('steer-submit-plan-injectNow'));
    typeAndEnter('插入说明');
    await waitFor(() => expect(m.steerCalls()).toHaveLength(1));
    expect(m.steerCalls()[0]?.json).toEqual({ content: '插入说明', attachments: [] });
    expect(queueTexts()).toEqual(['排队A']);
    expect(box().value).toBe('');
    expect(m.postRuns()).toHaveLength(1);
  });

  it('立即注入失败：原文经 draftBackfill 回填输入框不丢字，不入队', async () => {
    const errSpy = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
    const m = makePlanClient();
    m.steerError.error = new Error('409 无活跃轮次');
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });

    fireEvent.click(screen.getByTestId('steer-submit-plan-injectNow'));
    typeAndEnter('失败注入');
    // 等回填落定（错误路径 setState→提交→effect 回填跨批次）
    await waitFor(() => expect(box().value).toBe('失败注入'));
    expect(errSpy).toHaveBeenCalled();
    expect(m.steerCalls()).toHaveLength(1);
    expect(queueTexts()).toEqual([]);
  });

  it('下轮优先直发：入队即移队首（排队A/B 之前），当前轮终态后首个发出', async () => {
    const m = makePlanClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });

    // 先按默认排队两条，再切下轮优先提交第三条 → 队首
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    fireEvent.click(screen.getByTestId('steer-submit-plan-nextRound'));
    typeAndEnter('优先C');
    await waitFor(() => expect(queueTexts()).toEqual(['优先C', '排队A', '排队B']));
    // 持久化同步（promote 落盘）
    const raw = JSON.parse(localStorage.getItem(queueStorageKey('s-1')) ?? '[]') as Array<{
      text: string;
    }>;
    expect(raw.map((q) => q.text)).toEqual(['优先C', '排队A', '排队B']);

    // 当前轮终态：FIFO 首个发出=优先C，其后排队A、排队B 逐条一轮
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '优先C']));
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'r2' });
    await emitStream(m.postRuns()[1]!, { type: 'run_finished', runId: 'r2' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '优先C', '排队A']));
    await emitStream(m.postRuns()[2]!, { type: 'run_started', runId: 'r3' });
    await emitStream(m.postRuns()[2]!, { type: 'run_finished', runId: 'r3' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '优先C', '排队A', '排队B']));
  });
});

describe('ChatPage 队列条目编辑回填（回填式最简形态）', () => {
  it('编辑钮：摘除条目+原文回填输入框聚焦，队列与 localStorage 同步收窄', async () => {
    const m = makePlanClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));

    // 点排队B 的编辑：条目摘除、原文回填、输入框聚焦
    fireEvent.click(screen.getByRole('button', { name: '编辑待处理 排队B' }));
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));
    expect(box().value).toBe('排队B');
    expect(document.activeElement).toBe(box());
    const raw = JSON.parse(localStorage.getItem(queueStorageKey('s-1')) ?? '[]') as Array<{
      text: string;
    }>;
    expect(raw.map((q) => q.text)).toEqual(['排队A']);

    // 回填稿再提交（运行中默认排队语义）→ 重新入队
    fireEvent.keyDown(box(), { key: 'Enter' });
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    expect(m.steerCalls()).toHaveLength(0);
  });
});

describe('三态选择器与既有运行中控件并存（不回归）', () => {
  it('运行期同屏：提交去向选择器+四档审批快切+模型快切+会话配置+队列注入钮共存且各自可用', async () => {
    const m = makePlanClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮任务');
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务']));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));

    // 同屏共存断言（ComposerMenu 面只有 -trigger 形态 testid）
    expect(screen.getByTestId('steer-submit-plan')).toBeInTheDocument();
    expect(screen.getByTestId('composer-approval-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('composer-model-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('composer-controls-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('steer-queue-insert-now')).toBeInTheDocument();

    // 队列条目「注入当前轮」既有入口仍可用（走队列 beginSteerNow 链路）
    fireEvent.click(screen.getByTestId('steer-queue-insert-now'));
    await waitFor(() => expect(m.steerCalls()).toHaveLength(1));
    expect(m.steerCalls()[0]?.json).toEqual({ content: '排队A', attachments: [] });
    await waitFor(() => expect(queueTexts()).toEqual([]));

    // 四档审批快切点选仍走 PATCH settings（既有面回归守护）
    fireEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    const autoApprove = await screen.findByTestId('composer-approval-menu-item-auto_approve');
    fireEvent.click(autoApprove);
    await waitFor(() => {
      const patch = m.httpCalls.find(
        (c) => /\/api\/sessions\/s-1$/.test(c.path) && c.json !== undefined,
      );
      expect(patch?.json).toMatchObject({ settings: { approvalPolicy: 'auto_approve' } });
    });
    // 提交去向选择器不受影响（radio 默认仍排队选中）
    expect(screen.getByTestId('steer-submit-plan-queue').getAttribute('aria-checked')).toBe('true');
  });
});
