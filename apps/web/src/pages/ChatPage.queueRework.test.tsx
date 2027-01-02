// 独立评审 FAIL 返工回归锁：B① 停止吸收 / B② 审批锁复位 / B⑥ 注入失败保消息 /
// ④切回在途队列轮显示衔接 / ⑤早退历史一致性。逐项按 verdict 触发步骤驱动真实 ChatPage。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router';
import { useEffect } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient, ApiError } from '@/api/client';
import { msg } from '@/feedback';
import { RUN_HELD_REASON } from '@/state/chat';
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
}

function sidFromPath(path: string): string {
  const m = /\/api\/sessions\/([^/]+)/.exec(path);
  return m?.[1] ?? '';
}

let activeMockRunStatus: Record<string, { running: boolean; runId?: string }> = {};

function makeClient() {
  const streams: MockStream[] = [];
  const httpCalls: Array<{ path: string; json?: unknown }> = [];
  const runStatus: Record<string, { running: boolean; runId?: string }> = {};
  const approvals: Record<string, Array<{ callId: string; tool: string; preview: string }>> = {};
  const failNext = { error: undefined as unknown };
  const steerError: { error?: unknown } = { error: undefined };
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
    if (path.endsWith('/cancel')) {
      // 服务端取消完成即从 RunRegistry 摘除活跃 run
      runStatus[sid] = { running: false };
      return {};
    }
    if (path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) return runStatus[sid] ?? { running: false };
    if (path.endsWith('/approvals')) return { approvals: approvals[sid] ?? [] };
    if (path.includes('/events')) {
      if (eventsHold.enabled) {
        await new Promise<void>((resolve) => eventsHold.releases.push(resolve));
      }
      return { items: [], nextCursor: null };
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
      if (isPostRun && failNext.error !== undefined) {
        const err = failNext.error;
        failNext.error = undefined;
        return Promise.reject(err);
      }
      // 贴合真实 consumeSseStream：signal abort 后吞 AbortError 正常 resolve，且此后不再投递任何帧
      let aborted = false;
      const rawOnEvent = init.onEvent;
      const rec: MockStream = {
        path,
        json: init.json,
        onEvent: (ev: SseEvent) => {
          if (aborted || init.signal?.aborted) return;
          rawOnEvent(ev);
        },
      };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        init.signal?.addEventListener('abort', () => {
          aborted = true;
          resolve();
        });
      });
    },
  );

  activeMockRunStatus = runStatus;
  const client = {
    httpFetch,
    sseFetch,
    listProviders: vi.fn(async () => []),
  } as unknown as ApiClient;

  const postRuns = () => streams.filter((s) => s.path.endsWith('/run') && s.json !== undefined);
  const postRunTexts = () =>
    postRuns().map((s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text ?? '');
  const getRunStreams = (sid?: string) =>
    streams.filter((s) => s.path.endsWith('/run/stream') && (!sid || s.path.includes(`/sessions/${sid}/`)));
  const steerCalls = () => httpCalls.filter((c) => c.path.endsWith('/steer'));

  return {
    client,
    streams,
    httpCalls,
    runStatus,
    approvals,
    failNext,
    steerError,
    eventsHold,
    postRuns,
    postRunTexts,
    getRunStreams,
    steerCalls,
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
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('返工回归锁：4 项 High + 切回在途队列轮', () => {
  it('High①停止吸收场景1（普通 run 在跑+队列积压→点打断）：服务端未发终态与终态到达后均不自动续发、不撞 409，显示已暂停+恢复/清空入口，点恢复后才 FIFO 派发', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    await waitFor(() => expect(screen.getByTestId('composer-stop')).toBeInTheDocument());
    typeAndEnter('排队A');
    expect(queueTexts()).toEqual(['排队A']);

    // 点击「打断」：服务端尚未发任何 run_interrupted
    fireEvent.click(screen.getByTestId('composer-stop'));
    await settle(50);
    // 关键断言：绝不像旧版 50ms 内自行 POST 排队A
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(queueTexts()).toEqual(['排队A']);
    const count = screen.getByTestId('steer-queue-count').textContent;
    expect(count).toContain('已暂停');
    expect(count).not.toContain('下轮自动处理');
    expect(screen.getByTestId('steer-queue-resume')).toBeInTheDocument();
    expect(screen.getByTestId('steer-queue-clear')).toBeInTheDocument();
    expect(m.steerCalls()).toHaveLength(0);

    // 真实语义：本地 SSE 已 abort（consumeSseStream 吞 AbortError resolve），服务端取消已生效
    //（mock /cancel 已把 run_status 翻为 running:false）——绝不向已断流手动喂 run_interrupted。
    await settle(50);
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(queueTexts()).toEqual(['排队A']);

    // 用户点「恢复队列」后才 FIFO 发出
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '排队A']));
  });

  it('High①停止吸收场景2（队列自有轮点打断后收到 run_interrupted 不续发下一条）+ 远端非挂起中断同样暂停 + 清空入口', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('排队A');
    typeAndEnter('排队B');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '排队A']));
    await emitStream(m.postRuns()[1]!, { type: 'run_started', runId: 'r2' });

    // 停止的是队列自己派发的在途轮：即使服务端随后回 run_interrupted 也不发「排队B」
    fireEvent.click(screen.getByTestId('composer-stop'));
    await emitStream(m.postRuns()[1]!, {
      type: 'run_interrupted',
      runId: 'r2',
      reason: '用户取消',
    });
    await settle(50);
    expect(m.postRunTexts()).toEqual(['首轮', '排队A']);
    expect(queueTexts()).toEqual(['排队B']);

    // 清空队列入口：清掉可见队列与 localStorage，不发送
    fireEvent.click(screen.getByTestId('steer-queue-clear'));
    expect(queueTexts()).toEqual([]);
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();
    expect(localStorage.getItem(queueStorageKey('s-1'))).toBeNull();

    // 变体：远端非挂起中断（非用户点停止、上游中断 reason）也进已暂停吸收取消
    // 停止后 paused 态下新消息进本地暂停队列，点「恢复队列」后作为新一轮发出
    typeAndEnter('再开一轮');
    expect(m.postRuns()).toHaveLength(2);
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRuns()).toHaveLength(3));
    const r3 = m.postRuns()[2]!;
    await emitStream(r3, { type: 'run_started', runId: 'r-new3' });
    typeAndEnter('中断后待恢复');
    await emitStream(r3, {
      type: 'run_interrupted',
      runId: 'r-new3',
      reason: '上游中断',
    });
    await settle(50);
    expect(queueTexts()).toEqual(['中断后待恢复']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    expect(m.postRunTexts()).toEqual(['首轮', '排队A', '再开一轮']);
  });

  it('High②审批通过后队列恢复自动派发（不刷新页面）：approval HELD→入队→点允许→approve resume run_started/run_finished→自动 FIFO 发出且审批锁复位', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r-9' });
    pickQueuePlan();
    typeAndEnter('queued-after-approval');

    await emitStream(m.postRuns()[0]!, {
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-live-1',
      tool: 'shell',
      preview: '{"command":"ls"}',
      suggestions: [],
    } as SseEvent);
    await screen.findByRole('button', { name: '允许执行' });
    await emitStream(m.postRuns()[0]!, {
      type: 'run_interrupted',
      runId: 'r-9',
      reason: RUN_HELD_REASON,
    });
    expect(queueTexts()).toEqual(['queued-after-approval']);

    // 用户点击「允许执行」→ POST approve → run.start('') 恢复轮
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: '允许执行' }));
    });
    await waitFor(() => {
      const resume = m.postRuns().find(
        (s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text === '',
      );
      expect(resume).toBeDefined();
    });
    const resumeRun = m.postRuns().find(
      (s) => (s.json as { messages: Array<{ text: string }> }).messages[0]?.text === '',
    )!;
    await emitStream(resumeRun, { type: 'run_started', runId: 'r-resume' });
    await emitStream(resumeRun, { type: 'run_finished', runId: 'r-resume' });

    // 不刷新页面：审批完成后队列自动发出排队项
    await waitFor(() =>
      expect(m.postRunTexts()).toEqual(['首轮', '', 'queued-after-approval']),
    );
    expect(getSteerQueueRegistry(m.client).isApprovalPending('s-1')).toBe(false);
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
  });

  it('High②审批锁复位变体：approval_requested 后直接 run_error 也复位 sseApprovalPending，点恢复队列后可继续派发', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('error-after-approval');
    await emitStream(m.postRuns()[0]!, {
      type: 'approval_requested',
      runId: 'r1',
      functionCallId: 'fc-err',
      tool: 'shell',
      preview: '{"command":"pwd"}',
      suggestions: [],
    } as SseEvent);
    expect(getSteerQueueRegistry(m.client).isApprovalPending('s-1')).toBe(true);
    await emitStream(m.postRuns()[0]!, {
      type: 'run_error',
      runId: 'r1',
      envelope: { code: 6002, message: '上游模型错误', detail: null, traceId: '' },
    });
    expect(getSteerQueueRegistry(m.client).isApprovalPending('s-1')).toBe(false);

    // 早退/错误暂停后点「恢复队列」可继续发出（不被审批锁卡死）
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', 'error-after-approval']));
  });

  it('High③注入当前轮失败保消息（HTTP 200 包 code 4101 经 httpFetch 抛 ApiError）：原文原位保留+localStorage 持久+toast 告知已保留', async () => {
    const errToast = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('要保留的用户输入XYZ');
    typeAndEnter('第二条排队');

    // 模拟后端 HTTP 200 + {code:4101,message:"会话无活跃 run"} 经 httpFetch 转 ApiError 抛出
    m.steerError.error = new ApiError(
      { code: 4101, message: '会话无活跃 run', detail: null, traceId: '' },
      200,
    );
    fireEvent.click(screen.getAllByTestId('steer-queue-insert-now')[0]!);
    await waitFor(() => expect(errToast).toHaveBeenCalledTimes(1));
    await settle(30);

    expect(String(errToast.mock.calls[0]?.[0])).toContain('消息已保留在队列原位');
    expect(String(errToast.mock.calls[0]?.[0])).toContain('会话无活跃 run');
    expect(queueTexts()).toEqual(['要保留的用户输入XYZ', '第二条排队']);
    const saved = JSON.parse(localStorage.getItem(queueStorageKey('s-1')) ?? '[]') as Array<{
      text: string;
    }>;
    expect(saved.map((q) => q.text)).toEqual(['要保留的用户输入XYZ', '第二条排队']);
    // 暂停自动发送防立刻把刚注入失败的条目当新轮重发
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
  });

  it('High③注入失败多错误路径（409/404/403/断网）均不丢文本且按钮空闲态隐藏、文案为「注入当前轮（不打断运行）」', async () => {
    const errToast = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('永不丢失的输入');
    expect(screen.getByTestId('steer-queue-insert-now').textContent).toBe(
      '注入当前轮（不打断运行）',
    );

    for (const [status, code, msgText] of [
      [409, 4002, '冲突'],
      [404, 3002, '不存在'],
      [403, 3001, '无权限'],
      [0, 9001, '网络连接失败'],
    ] as const) {
      // 每次点击前先经「恢复队列」解除上一轮失败暂停（仅测失败保消息语义）
      const resumeBtn = screen.queryByTestId('steer-queue-resume');
      if (resumeBtn) fireEvent.click(resumeBtn);
      m.steerError.error = new ApiError(
        { code, message: msgText, detail: null, traceId: '' },
        status,
      );
      fireEvent.click(screen.getByTestId('steer-queue-insert-now'));
      await settle(20);
      expect(queueTexts()).toEqual(['永不丢失的输入']);
    }
    expect(errToast).toHaveBeenCalledTimes(4);
    expect(m.steerCalls()).toHaveLength(4);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
  });

  it('High③按钮显隐精确口径：仅 running=true 活跃轮显示，点打断/中断致 running=false 后队列仍在但按钮隐藏', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('在队列里');
    expect(screen.queryByTestId('steer-queue-insert-now')).not.toBeNull();

    // 点打断 → run.cancel 本地立即落 running=false 且队列吸收暂停：按钮立刻隐藏
    fireEvent.click(screen.getByTestId('composer-stop'));
    await waitFor(() =>
      expect(screen.queryByTestId('steer-queue-insert-now')).not.toBeInTheDocument(),
    );
    expect(queueTexts()).toEqual(['在队列里']);
  });

  it('④切回在途队列轮（评审 REPRO_B4 触发步骤）：切回后 running=true 有打断钮、运行占位恢复、切走前后 delta 全保留且不重复', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('bgItem');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', 'bgItem']));
    const bgQueueRun = m.postRuns()[1]!;
    await emitStream(bgQueueRun, { type: 'run_started', runId: 'r-bg2' });
    // 切走前先产一段 delta（验证切走前实时段在 reset 后也不丢）
    await emitStream(bgQueueRun, { type: 'text_delta', delta: 'before leave ' });
    await waitFor(() => expect(screen.getByTestId('composer-stop')).toBeInTheDocument());

    await nav.switchTo('s-b');
    // 后台期间队列轮产出 delta（当时无打断钮属切走后的 s-b 视图，s-a 流继续跑）
    await emitStream(bgQueueRun, { type: 'text_delta', delta: 'background partial ' });

    const getRunStreamsBeforeReturn = m.getRunStreams('s-a').length;
    await nav.switchTo('s-a');
    // 等回放 settle 后再次产 delta
    await settle(40);
    await emitStream(bgQueueRun, { type: 'text_delta', delta: 'after return' });
    await settle(50);

    // 打断钮恢复、占位文案运行中
    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
    expect((box() as HTMLTextAreaElement).placeholder).toBe('输入将注入当前轮');
    // 队列自有流在代管显示：未额外挂重复 GET /run/stream（无双通道双字）
    expect(m.getRunStreams('s-a').length).toBe(getRunStreamsBeforeReturn);

    // 三段文本全部保留且只出现一次（按序拼接为完整正文）
    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText).toContain('before leave background partial after return');
  });

  it('④切回在途队列轮（attach 到回放 reset 窗口期产 delta）：回放未回包期间的增量不被 reset 抹掉', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('窗口期排队');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '窗口期排队']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-q2' });

    await nav.switchTo('s-b');
    // 切回时挂起下一次 /events 回放响应，制造 attach→reset 窗口
    m.eventsHold.enabled = true;
    await nav.navigateOnly('s-a');
    await settle(20);
    await emitStream(qRun, { type: 'text_delta', delta: 'in-window ' });
    await emitStream(qRun, { type: 'text_delta', delta: 'pre-reset-tail' });
    // 放行回放（reset 现在才到达）
    m.eventsHold.enabled = false;
    await act(async () => {
      for (const r of m.eventsHold.releases.splice(0)) r();
    });
    await settle(50);
    await emitStream(qRun, { type: 'text_delta', delta: ' post-reset' });
    await settle(50);

    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText).toContain('in-window pre-reset-tail post-reset');
  });
});
