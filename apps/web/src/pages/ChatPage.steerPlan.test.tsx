// ChatPage 提交去向（item 331 Q1 去向菜单：默认立即发/排队/注入当前轮）+ 审批
// 挂起降噪（item 331 §三.4）页面级装配测试：三路提交分流各自断言（默认立即发=
// 入队置队首 / 显式排队=FIFO 回归守护 / 注入当前轮 POST /steer）、编辑回填
//（摘条目+原文回填输入框+持久化）、注入失败原文还原、审批挂起两态（注入钮隐藏/
// 强制排队文案分流/粘性立即发被覆盖）、与四档审批快切/模型快切等既有运行中控件
// 并存。断言纪律与 ChatPage.queue 系一致：中文文案、testid 寻址、中文注释。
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

/** 去向菜单选档（item 331 Q1：触发器开菜单 → 点选目标项）。 */
function pickPlan(plan: string): void {
  fireEvent.click(screen.getByTestId('composer-plan-menu-trigger'));
  fireEvent.click(screen.getByTestId(`composer-plan-menu-item-${plan}`));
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

/** 开轮：首轮空闲直发 + run_started（多数用例的前置）。 */
async function startFirstRun(m: ReturnType<typeof makePlanClient>, text = '首轮任务') {
  renderChatAt(m.client, 's-1');
  await screen.findByTestId('composer');
  await settle();
  typeAndEnter(text);
  await waitFor(() => expect(m.postRunTexts()).toEqual([text]));
  await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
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

describe('ChatPage 提交去向（默认立即发/排队/注入当前轮）', () => {
  it('默认立即发：运行中提交入队即置队首（后提交的在前），当前轮终态后按新序派发', async () => {
    const m = makePlanClient();
    await startFirstRun(m);

    // 默认（不点菜单）：立即发——A、B 依次入队且各置队首 → 后提交的 B 在前
    typeAndEnter('立即发A');
    await waitFor(() => expect(queueTexts()).toEqual(['立即发A']));
    typeAndEnter('立即发B');
    await waitFor(() => expect(queueTexts()).toEqual(['立即发B', '立即发A']));
    expect(m.steerCalls()).toHaveLength(0);
    // 持久化同步（promote 落盘）
    const raw = JSON.parse(localStorage.getItem(queueStorageKey('s-1')) ?? '[]') as Array<{
      text: string;
    }>;
    expect(raw.map((q) => q.text)).toEqual(['立即发B', '立即发A']);

    // 当前轮终态：队首 B 先发，其后 A
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '立即发B']));
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'r2' });
    await emitStream(m.postRuns()[1]!, { type: 'run_finished', runId: 'r2' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '立即发B', '立即发A']));
  });

  it('选排队：FIFO 回归守护——显式排队提交按序追加不置队首（既有语义零漂移）', async () => {
    const m = makePlanClient();
    await startFirstRun(m);

    // 切「排队」再提交：按序追加
    pickPlan('queue');
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));
    typeAndEnter('排队B');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    expect(m.steerCalls()).toHaveLength(0);

    // 当前轮终态：FIFO 逐条一轮
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '排队A']));
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'r2' });
    await emitStream(m.postRuns()[1]!, { type: 'run_finished', runId: 'r2' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮任务', '排队A', '排队B']));
  });

  it('选注入当前轮：提交走 POST /steer 不入队，输入框清空', async () => {
    const m = makePlanClient();
    await startFirstRun(m);
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));

    // 切「注入当前轮」再提交：/steer 直达、不入队、草稿清空
    pickPlan('injectNow');
    typeAndEnter('插入说明');
    await waitFor(() => expect(m.steerCalls()).toHaveLength(1));
    expect(m.steerCalls()[0]?.json).toEqual({ content: '插入说明', attachments: [] });
    expect(queueTexts()).toEqual(['排队A']);
    expect(box().value).toBe('');
    expect(m.postRuns()).toHaveLength(1);
  });

  it('注入失败：原文经 draftBackfill 回填输入框不丢字，不入队', async () => {
    const errSpy = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
    const m = makePlanClient();
    m.steerError.error = new Error('409 无活跃轮次');
    await startFirstRun(m);

    pickPlan('injectNow');
    typeAndEnter('失败注入');
    // 等回填落定（错误路径 setState→提交→effect 回填跨批次）
    await waitFor(() => expect(box().value).toBe('失败注入'));
    expect(errSpy).toHaveBeenCalled();
    expect(m.steerCalls()).toHaveLength(1);
    expect(queueTexts()).toEqual([]);
  });

  it('显式立即发（粘性默认回显）：切「排队」入队两条后再切回「立即发」，新提交越过既有队列置队首', async () => {
    const m = makePlanClient();
    await startFirstRun(m);

    // 排队两条在前
    pickPlan('queue');
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    // 切回立即发（默认档）：优先C 越过 A、B 置队首
    pickPlan('nextRound');
    typeAndEnter('优先C');
    await waitFor(() => expect(queueTexts()).toEqual(['优先C', '排队A', '排队B']));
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
  it('编辑钮：摘除条目+原文回填输入框聚焦，队列与 localStorage 同步收窄；回填稿按默认去向再入队置队首', async () => {
    const m = makePlanClient();
    await startFirstRun(m);

    // 排队两条（显式排队——编辑回填语义与去向无关，FIFO 断言最直观）
    pickPlan('queue');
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

    // 回填稿再提交（当前粘性=排队）→ FIFO 重新入队
    fireEvent.keyDown(box(), { key: 'Enter' });
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    expect(m.steerCalls()).toHaveLength(0);
  });
});

describe('审批挂起降噪（item 331 §三.4 页面装配）', () => {
  it('挂起两态：注入钮隐藏+文案分流+强制排队；resolve 后恢复注入钮与默认文案', async () => {
    const m = makePlanClient();
    await startFirstRun(m);
    // 排队两条在场（显式排队——降噪断言与去向正交）
    pickPlan('queue');
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B']));
    expect(screen.getAllByTestId('steer-queue-insert-now')).toHaveLength(2);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('下轮自动处理');

    // 审批挂起：注入钮隐藏（canSteerNow 收窄）、队列头分流、占位分流、去向菜单锁定
    await emitStream(m.postRuns()[0]!, {
      type: 'approval_requested',
      runId: 'r1',
      functionCallId: 'call-x1',
      tool: 'shell',
      preview: '危险命令',
      suggestions: [],
    } as SseEvent);
    await waitFor(() => expect(screen.getByText(/危险命令/)).toBeInTheDocument());
    expect(screen.queryByTestId('steer-queue-insert-now')).not.toBeInTheDocument();
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('审批结束后自动处理');
    expect(box().placeholder).toBe('等待审批中——输入将排队，审批结束后自动处理');
    const trigger = screen.getByTestId(
      'composer-plan-menu-trigger',
    ) as HTMLButtonElement;
    expect(trigger.disabled).toBe(true);
    expect(trigger).toHaveTextContent('排队（审批结束后自动处理）');

    // 挂起中提交：强制排队——粘性排队保持 FIFO，两条按序追加不 promote
    typeAndEnter('挂起中甲');
    typeAndEnter('挂起中乙');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A', '排队B', '挂起中甲', '挂起中乙']));
    expect(m.steerCalls()).toHaveLength(0);

    // 审批 resolve：注入钮回场、队列头/占位回默认、去向菜单解禁
    await emitStream(m.postRuns()[0]!, {
      type: 'approval_resolved',
      functionCallId: 'call-x1',
      tool: 'shell',
      outcome: 'approved',
    } as SseEvent);
    await waitFor(() =>
      expect(screen.getByTestId('steer-queue-count').textContent).toContain('下轮自动处理'),
    );
    expect(screen.getAllByTestId('steer-queue-insert-now')).toHaveLength(4);
    expect(box().placeholder).toBe('继续输入以排队后续修改');
    expect(
      (screen.getByTestId('composer-plan-menu-trigger') as HTMLButtonElement).disabled,
    ).toBe(false);
  });
});

describe('去向菜单与既有运行中控件并存（不回归）', () => {
  it('运行期同屏：提交去向菜单+四档审批快切+模型快切+会话配置+队列注入钮共存且各自可用', async () => {
    const m = makePlanClient();
    await startFirstRun(m);
    typeAndEnter('排队A');
    await waitFor(() => expect(queueTexts()).toEqual(['排队A']));

    // 同屏共存断言（ComposerMenu 面只有 -trigger 形态 testid）
    expect(screen.getByTestId('composer-plan-menu-trigger')).toBeInTheDocument();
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
    // 提交去向菜单不受影响（触发器回显默认立即发）
    expect(screen.getByTestId('composer-plan-menu-trigger')).toHaveTextContent('立即发');
  });
});
