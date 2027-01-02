// ChatPage 子代理在途徽标（G1 runEnded 补拉 + notice 到达自动刷新）页面级装配
// 测试：owner 真机主诉场景（主回合带着未回子代理结束、SubagentStarted 帧竞态
// 丢失 → UI 空闲假象）在 mock 客户端下还原——run_finished 一刻补拉 GET /subagents
// → pill「活跃中 N」立即在位；运行期无补拉（负例：徽标不出现）；steer_accepted
// 到达（Steered 臂回报注入）触发同通道补拉。断言纪律与 ChatPage.queue 系一致：
// 中文文案、testid 寻址、中文注释。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { ApiClient } from '@/api/client';
import type { SseEvent, SubagentSnapshot } from '@/api/types';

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

/** 子代理快照夹具（wire v4 全字段——pill 渲染消费面）。 */
function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调研员',
    agent: 'root',
    status: 'running',
    mode: 'fresh',
    sessionId: 'subagent-sa-1',
    parentSessionId: 's-1',
    depth: 1,
    runs: 1,
    task: '调查依赖问题',
    resultPreview: null,
    errorPreview: null,
    toolCount: null,
    currentTool: null,
    diffStats: null,
    notifyParent: true,
    createdAt: new Date(Date.now() - 65_000).toISOString(),
    updatedAt: new Date().toISOString(),
    ...overrides,
  };
}

function makePillClient() {
  const streams: MockStream[] = [];
  const runStatus: Record<string, { running: boolean }> = {};
  const subagentsData: Record<string, SubagentSnapshot[]> = { 's-1': [] };
  const httpCalls: Array<{ path: string }> = [];

  const httpFetch = vi.fn(async (path: string) => {
    httpCalls.push({ path });
    const sid = sidFromPath(path);
    if (path.endsWith('/health')) {
      return { status: 'ok', version: 'test', capabilities: ['subagent'] };
    }
    if (path.endsWith('/steer')) return { steerId: 'st-1' };
    if (path.endsWith('/cancel') || path.endsWith('/approve')) return {};
    if (path.endsWith('/run')) return runStatus[sid] ?? { running: false };
    if (path.endsWith('/approvals')) return { approvals: [] };
    if (path.includes('/events')) return { items: [], nextCursor: null };
    if (path.endsWith('/subagents')) return subagentsData[sid] ?? [];
    if (path.endsWith('/goal')) return {};
    if (path.includes('/models')) return [];
    if (/\/api\/sessions\/[^/]+$/.test(path))
      return { id: sid, title: `标题-${sid}`, teamId: 't-1' };
    return null;
  });

  const sseFetch = vi.fn(
    (path: string, init: { json?: unknown; signal?: AbortSignal; onEvent: SseHandler }) => {
      const rec: MockStream = { path, json: init.json, onEvent: init.onEvent };
      streams.push(rec);
      return new Promise<void>((resolve) => {
        init.signal?.addEventListener('abort', () => resolve());
      });
    },
  );

  const client = { httpFetch, sseFetch } as unknown as ApiClient;

  const postRuns = () => streams.filter((s) => s.path.endsWith('/run') && s.json !== undefined);
  const subagentFetches = () => httpCalls.filter((c) => c.path.endsWith('/subagents')).length;

  // 模拟服务端 RunRegistry：run_started 登记活跃，三终态帧到达即摘除
  const emit = async (stream: MockStream, ev: SseEvent): Promise<void> => {
    const sid = sidFromPath(stream.path);
    if (ev.type === 'run_started') runStatus[sid] = { running: true };
    if (ev.type === 'run_finished' || ev.type === 'run_error' || ev.type === 'run_interrupted') {
      runStatus[sid] = { running: false };
    }
    await act(async () => {
      stream.onEvent(ev);
    });
  };

  return { client, streams, subagentsData, postRuns, subagentFetches, emit };
}

function renderChatAt(client: ApiClient, initialSid: string) {
  render(
    <ApiClientProvider client={client}>
      <CapabilitiesProvider client={client}>
        <MemoryRouter initialEntries={[`/sessions/${initialSid}`]}>
          <Routes>
            <Route path="/sessions/:id" element={<ChatPage />} />
          </Routes>
        </MemoryRouter>
      </CapabilitiesProvider>
    </ApiClientProvider>,
  );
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

afterEach(async () => {
  cleanup();
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('ChatPage 子代理在途徽标（G1 runEnded 补拉 + notice 到达刷新）', () => {
  it('owner 竞态形态：Started 帧丢失 → 运行期徽标不出现；run_finished 一刻补拉 →「活跃中 1」立即在位', async () => {
    const m = makePillClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    // 挂载回读（快照空 → 徽标不挂）
    await waitFor(() => expect(m.subagentFetches()).toBe(1));
    await settle();

    // 主回合开始（Started 帧丢失——subagent_started 不发）
    typeAndEnter('调研一下');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await m.emit(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    await settle();
    expect(screen.queryByTestId('subagent-activity-pill')).not.toBeInTheDocument();
    // 运行期无补拉（负例：runEnded 未触发时徽标不出现）
    expect(m.subagentFetches()).toBe(1);

    // 主回合正常结束：runEnded false→true 补拉——此时快照面子代理仍在途
    m.subagentsData['s-1'] = [snap({ id: 'sa-1', status: 'running' })];
    await m.emit(m.postRuns()[0]!, { type: 'run_finished', runId: 'r1' });
    // item 337 B3：活跃期游标续拉每 tick 顺带 onTick 刷新快照（idle+活跃期后台
    // 轮询）——补拉次数不再恰为 2，下界断言保「补拉已发生」语义
    await waitFor(() => expect(m.subagentFetches()).toBeGreaterThanOrEqual(2));
    await waitFor(() => {
      expect(screen.getByTestId('subagent-activity-pill')).toBeInTheDocument();
      expect(screen.getByTestId('subagent-activity-count').textContent).toContain('活跃中 1');
    });
  });

  it('notice 到达自动刷新：运行中 steer_accepted 到达（Steered 臂回报注入）→ 补拉快照 → 徽标收敛', async () => {
    const m = makePillClient();
    renderChatAt(m.client, 's-1');
    await screen.findByTestId('composer');
    await waitFor(() => expect(m.subagentFetches()).toBe(1));

    typeAndEnter('调研一下');
    await waitFor(() => expect(m.postRuns()).toHaveLength(1));
    await m.emit(m.postRuns()[0]!, { type: 'run_started', runId: 'r1' });
    await settle();
    expect(m.subagentFetches()).toBe(1);
    expect(screen.queryByTestId('subagent-activity-pill')).not.toBeInTheDocument();

    // Steered 臂：回报注入活跃轮 → 框架步边界消费发 steer_accepted → steerNote
    // 置位 → 宿主页补拉（此刻快照面子代理已完成 → 徽标翻已结束）
    m.subagentsData['s-1'] = [snap({ id: 'sa-1', status: 'completed' })];
    await m.emit(m.postRuns()[0]!, {
      type: 'steer_accepted',
      note: 'steer x 已注入',
    });
    // B3 宽限窗（活跃沿 90s）内 onTick 轮询与本触发的补拉并存——下界断言同上
    await waitFor(() => expect(m.subagentFetches()).toBeGreaterThanOrEqual(2));
    await waitFor(() => {
      expect(screen.getByTestId('subagent-activity-pill')).toBeInTheDocument();
      expect(screen.getByTestId('subagent-activity-count').textContent).toContain('已结束 1');
    });
    // steer 内联提示同帧在场（既有消费面不回归）
    expect(screen.getByTestId('steer-notice')).toBeInTheDocument();
  });
});
