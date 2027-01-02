// 返工2回归锁（复审 rereview 1 High + 3 Medium + Low toast）：
// ①普通轮停止后 busy 不滞留（真实 abort→consumeSseStream 吞 AbortError resolve、不发服务端 run_interrupted）
// ②isUserTurnPersisted ordinal 水位（b1 同文连续两条 / b2 窗口插行与超分页、查询失败不吞原文）
// ③多步已落库前序正文不重复 + 工具/文本原序衔接
// ④队列流干净 EOF 无终态帧清理 activeQueueRun + 重排暂停 + 恢复可解
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router';
import { useEffect } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import type { ApiClient } from '@/api/client';
import { msg } from '@/feedback';
import { getSteerQueueRegistry } from '@/state/steerQueue';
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
  aborted: boolean;
  onEvent: SseHandler;
  finish: () => void;
}

function sidFromPath(path: string): string {
  const m = /\/api\/sessions\/([^/]+)/.exec(path);
  return m?.[1] ?? '';
}

function row(ordinal: number, kind: string, role: number | null, text: string) {
  return { ordinal, kind, role, text, createdAt: new Date().toISOString(), meta: null };
}

function makeClient() {
  const streams: MockStream[] = [];
  const httpCalls: Array<{ path: string; json?: unknown }> = [];
  const runStatus: Record<string, { running: boolean; runId?: string }> = {};
  const eventItems: Record<string, Array<Record<string, unknown>>> = {};
  const failNext = { error: undefined as unknown };
  const failHistoryCheck = { enabled: false };
  const infiniteEvents = { enabled: false };
  const abortResolved = { count: 0 };

  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    httpCalls.push({ path, json: init?.json });
    const sid = sidFromPath(path);
    if (path.endsWith('/steer')) return { steerId: 'st-1' };
    if (path.endsWith('/cancel')) {
      runStatus[sid] = { running: false };
      return {};
    }
    if (path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) return runStatus[sid] ?? { running: false };
    if (path.endsWith('/approvals')) return { approvals: [] };
    if (path.includes('/events')) {
      if (infiniteEvents.enabled) {
        // 每页恒满 1000 条且永远有 nextCursor（模拟超分页上限未拉全）
        const cm = /[?&]cursor=([^&]*)/.exec(path);
        const curNum = cm?.[1] ? Number(decodeURIComponent(cm[1])) : 0;
        const startOrd = Number.isFinite(curNum) ? curNum : 0;
        const growing = Array.from({ length: 1000 }, (_, i) =>
          row(startOrd + i + 1, 'message', 2, `历史${i}`),
        );
        return { items: growing, nextCursor: String(startOrd + 1000) };
      }
      if (failHistoryCheck.enabled) {
        throw new Error('历史查询网络故障');
      }
      return { items: eventItems[sid] ?? [], nextCursor: null };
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
      const rec: MockStream = {
        path,
        json: init.json,
        aborted: false,
        onEvent: (ev: SseEvent) => {
          // 与真实 consumeSseStream 一致：signal 中止后即使 bus 发来帧也不投递
          if (rec.aborted || init.signal?.aborted) return;
          init.onEvent(ev);
        },
        finish: () => {},
      };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        rec.finish = () => resolve();
        init.signal?.addEventListener('abort', () => {
          rec.aborted = true;
          // 与 consumeSseStream 吞 isAbortError 一致：正常 resolve 而非 reject
          abortResolved.count += 1;
          resolve();
        });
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

  return {
    client,
    streams,
    httpCalls,
    runStatus,
    eventItems,
    failNext,
    failHistoryCheck,
    infiniteEvents,
    abortResolved,
    postRuns,
    postRunTexts,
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

function queueTexts(): string[] {
  return screen
    .queryAllByTestId('steer-queue-item')
    .map((el) => el.querySelector('.composer-queue-text')?.textContent ?? '');
}

function hasUserBubble(text: string): boolean {
  return screen.getAllByTestId('user-bubble').some((el) => (el.textContent ?? '').includes(text));
}

afterEach(async () => {
  cleanup();
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('返工2回归锁（1 High + 3 Medium）', () => {
  it('①High 普通轮停止后 busy 不滞留（真实 abort→resolve 不投 run_interrupted）：空队列停止不卡 busy，新消息进暂停队列点恢复立即发出', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    await waitFor(() => expect(screen.getByTestId('composer-stop')).toBeInTheDocument());

    // 队列空时点打断：consumeSseStream 吞 AbortError 使流 promise 正常 resolve，服务端取消生效
    fireEvent.click(screen.getByTestId('composer-stop'));
    await settle(50);
    expect(m.abortResolved.count).toBeGreaterThanOrEqual(1); // 确认 abort→resolve 路径真实走到
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();

    // 停止后 paused=true 吸收语义（终审①口径）：新消息进已暂停队列不直发撞 409；
    // busy 未滞留故点「恢复队列」立即 FIFO 发出（旧 busy 卡死实现此处恢复也发不出）
    typeAndEnter('停止后的新提问');
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(queueTexts()).toEqual(['停止后的新提问']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '停止后的新提问']));
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
  });

  it('①High 普通轮带队列停止后恢复真发出：不靠死后喂 run_interrupted，恢复队列点下即 FIFO 派发不翻假文案', async () => {
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('停止前排队A');
    fireEvent.click(screen.getByTestId('composer-stop'));
    await settle(50);
    expect(m.postRunTexts()).toEqual(['首轮']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');

    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '停止前排队A']));
    await waitFor(() => expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument());
  });

  it('②b1 同文连续两条：本轮「继续」未落库时水位 ordinal>2 不误配上一轮 ordinal=1 的「继续」，恢复发原文不发空轮', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    // 上一轮历史里已有一条 user「继续」（ordinal=1）
    m.eventItems['s-1'] = [row(1, 'message', 1, '继续'), row(2, 'message', 2, '上一轮回答')];
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('继续');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '继续']));

    // 本轮「继续」后端 B1 落库失败：/events 里仍然只有 ordinal=1 的旧「继续」，未新增行
    await emitStream(m.postRuns()[1]!, {
      type: 'run_error',
      runId: 'r2',
      envelope: { code: 4301, message: '模型未配置', detail: null, traceId: '' },
    });
    await settle(50);
    expect(queueTexts()).toEqual(['继续']);

    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    // 正确行为：重发原文 text:'继续' 一轮；绝不能发 text:'' 空恢复轮吞掉输入
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '继续', '继续']));
    expect(m.postRunTexts()).not.toContain('');
  });

  it('②b2a 窗口内插入其它来源 user 行：水位后 any 匹配仍认本轮已落库行，不删泡不重发原文（恢复只跑空轮）', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    m.eventItems['s-1'] = [row(1, 'message', 1, '首轮')];
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r0' });
    pickQueuePlan();
    typeAndEnter('原始请求');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r0' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '原始请求']));
    // 队列轮派发时历史最大 ordinal=1（水位=1）
    // 本轮已落库 user 行 ordinal=5（>水位1），且窗口内另一来源又插了 ordinal=6 的不同 user 行
    m.eventItems['s-1'] = [
      row(1, 'message', 1, '旧行'),
      row(5, 'message', 1, '原始请求'),
      row(6, 'message', 1, '另一来源插话'),
    ];
    await emitStream(m.postRuns()[1]!, {
      type: 'run_error',
      runId: 'r-early',
      envelope: { code: 4301, message: '启动失败', detail: null, traceId: '' },
    });
    await settle(50);

    // 核实已落库：保留用户泡、不丢消息；恢复队列只跑空文本恢复轮不重发原文
    expect(hasUserBubble('原始请求')).toBe(true);
    expect(queueTexts()).toEqual(['原始请求']);
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '原始请求', '']));
  });

  it('②b2b 超分页上限未拉全与历史查询失败（null 保守路径）：不吞原文也不盲重发，原文保留队列可后续恢复', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('不丢的原文指令');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '不丢的原文指令']));

    // 超分页上限：/events 恒有下一页 → 核实返回 null（未拉全）→ 原文保留退回暂停，不发空轮
    m.infiniteEvents.enabled = true;
    await emitStream(m.postRuns()[1]!, {
      type: 'run_error',
      runId: 'r2',
      envelope: { code: 9001, message: '装配失败', detail: null, traceId: '' },
    });
    await settle(80);
    expect(queueTexts()).toEqual(['不丢的原文指令']);
    expect(m.postRunTexts()).toEqual(['首轮', '不丢的原文指令']);

    // 点击恢复仍超分页查不全：继续保持原文在队列与屏幕，不发任何新轮（不吞原文也不盲重发）
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await settle(80);
    expect(queueTexts()).toEqual(['不丢的原文指令']);
    expect(m.postRunTexts()).toEqual(['首轮', '不丢的原文指令']);

    // 查询异常路径同样保守保留：关掉分页无限，改抛网络异常
    m.infiniteEvents.enabled = false;
    m.failHistoryCheck.enabled = true;
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await settle(50);
    expect(queueTexts()).toEqual(['不丢的原文指令']);
    expect(hasUserBubble('不丢的原文指令')).toBe(true);
    expect(m.postRunTexts()).toEqual(['首轮', '不丢的原文指令']);

    // 历史恢复可读且仍无该行（ordinal 水位内查不到）→ 恢复后按原文发出不丢字
    m.failHistoryCheck.enabled = false;
    m.eventItems['s-1'] = [row(1, 'message', 1, '首轮')];
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() =>
      expect(m.postRunTexts()).toEqual(['首轮', '不丢的原文指令', '不丢的原文指令']),
    );
  });

  it('③Medium 多步已落库前序正文不重复且工具/文本按原序交错衔接（不全量重放已落库步骤 delta）', async () => {
    const m = makeClient();
    const nav = renderChatAt(m.client, 's-a');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('多步任务');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '多步任务']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-q' });

    // 第 1 步：流式正文「第一步回答」完成 → 工具调用开始/完成（deliver 先落本步 MESSAGE 行再发工具 SSE）
    await emitStream(qRun, { type: 'text_delta', delta: '第一步回答' });
    await emitStream(qRun, {
      type: 'tool_call_started',
      callId: 'c1',
      tool: 'shell',
    });
    await emitStream(qRun, {
      type: 'tool_call_finished',
      callId: 'c1',
      tool: 'shell',
      isError: false,
      summary: 'ok',
      response: {},
    });
    // 第 2 步：流式输出「第二步开头」（步骤 2 未完结未落整行）时切走
    await emitStream(qRun, { type: 'text_delta', delta: '第二步开头' });
    await nav.switchTo('s-b');
    await emitStream(qRun, { type: 'text_delta', delta: '第二步中段' });

    // 切回回放快照（/events）：已含第 1 步落库正文与工具行、但不含未完结的第 2 步正文
    m.eventItems['s-a'] = [
      row(20, 'message', 1, '多步任务'),
      row(21, 'run_started', null, ''),
      row(22, 'message', 2, '第一步回答'),
      {
        ordinal: 23,
        kind: 'tool_call',
        role: null,
        text: 'shell',
        meta: { callId: 'c1', args: '{"command":"ls"}' },
        createdAt: new Date().toISOString(),
      },
      {
        ordinal: 24,
        kind: 'tool_result',
        role: null,
        text: 'shell',
        meta: { callId: 'c1', response: {}, isError: false },
        createdAt: new Date().toISOString(),
      },
    ] as Array<Record<string, unknown>>;
    await nav.switchTo('s-a');
    await emitStream(qRun, { type: 'text_delta', delta: '第二步尾段' });
    await settle(60);

    // 1) 第 1 步正文只在列表出现一次（不新开重复泡）
    const listText = screen.getByTestId('message-list').textContent ?? '';
    expect(listText.split('第一步回答').length - 1).toBe(1);
    // 2) 正文气泡顺序 = 第1步正文、第2步完整正文（第2步不粘连进第1步泡也不插到工具前）
    const assistantTexts = screen
      .getAllByTestId('assistant-body')
      .map((el) => (el.textContent ?? '').replace(/工作中.*$/u, ''));
    expect(assistantTexts).toEqual(['第一步回答', '第二步开头第二步中段第二步尾段']);
    // 3) 打断钮保持可用（轮仍在跑）
    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
  });

  it('④Medium 队列流干净 EOF 无终态帧（未 run_started 即 FIN）：清 activeQueueRun + 退回重排暂停 + toast 提示，点恢复可重新发出', async () => {
    const warn = vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('EOF待重排');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', 'EOF待重排']));
    const qRun = m.postRuns()[1]!;

    // 模拟干净 FIN EOF：未发任何终态帧，sseFetch promise 正常 resolve
    m.eventItems['s-1'] = [];
    await act(async () => {
      qRun.finish();
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(getSteerQueueRegistry(m.client).hasActiveQueueRun('s-1')).toBe(false),
    );
    await waitFor(() => expect(queueTexts()).toEqual(['EOF待重排']));
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    expect(warn).toHaveBeenCalled();
    expect(String(warn.mock.calls[warn.mock.calls.length - 1]?.[0])).toContain('暂停自动发送');
    expect(getSteerQueueRegistry(m.client).isBusy('s-1')).toBe(false);

    // 点「恢复队列」可解开重发
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', 'EOF待重排', 'EOF待重排']));
  });

  it('④Medium 队列流 run_started 后干净 EOF 无终态：清在途占用与假 running，剩余队列暂停不丢，恢复后 FIFO 续发', async () => {
    vi.spyOn(msg, 'warning').mockImplementation(() => undefined);
    const m = makeClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await settle();

    typeAndEnter('首轮');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await emitStream(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    pickQueuePlan();
    typeAndEnter('第一轮队列');
    typeAndEnter('EOF后剩余队列');
    await emitStream(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '第一轮队列']));
    const qRun = m.postRuns()[1]!;
    await emitStream(qRun, { type: 'run_started', runId: 'r-q1' });

    // 服务端已把该 run 收尾但未推终态即关流：runStatus 已 running:false
    m.runStatus['s-1'] = { running: false };
    await act(async () => {
      qRun.finish();
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(getSteerQueueRegistry(m.client).hasActiveQueueRun('s-1')).toBe(false),
    );
    expect(queueTexts()).toEqual(['EOF后剩余队列']);
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('已暂停');
    // 本条不二次重发
    expect(m.postRunTexts()).toEqual(['首轮', '第一轮队列']);

    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    await waitFor(() => expect(m.postRunTexts()).toEqual(['首轮', '第一轮队列', 'EOF后剩余队列']));
  });
});
