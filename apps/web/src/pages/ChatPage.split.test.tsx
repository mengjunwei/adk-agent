// ChatPage 子代理分屏交互测试（分屏交互批）：点工具流入口开右栏面板（URL 写
// ?child=）+ 关闭钮回单栏（URL 移除）+ 刷新态直达分屏（query 装载面板与剥前缀
// 请求）+ 面板头快照就位。断言纪律与既有 ChatPage 测试一致：mock client 短路、
// 中文文案、testid 寻址、中文注释。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeAll, afterEach, describe, expect, it, vi } from 'vitest';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { ApiClient } from '@/api/client';
import type { SubagentSnapshot } from '@/api/types';

// jsdom 无布局引擎：MessageList 虚拟化需非零视口（ChatPage.test 同款 stub）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

afterEach(cleanup);

/** 快照夹具（wire v4 同款口径——subagentStatus 单源）。 */
function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'completed',
    mode: 'fresh',
    sessionId: 'subagent-c1',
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
    createdAt: '2026-12-08T00:00:00Z',
    updatedAt: '2026-12-08T00:00:00Z',
    ...overrides,
  };
}

/** 子会话事件（业务行工具流 + 报告全文——面板主体的渲染源）。 */
const CHILD_EVENTS = {
  items: [
    { ordinal: 1, kind: 'message', role: 1, text: '调查依赖问题', meta: null, createdAt: '2026-12-08T00:00:00Z' },
    { ordinal: 2, kind: 'message', role: 2, text: '子代理报告全文：根因是版本冲突。', meta: null, createdAt: '2026-12-08T00:00:10Z' },
  ],
  nextCursor: null,
};

/** mock client：health 报 subagent 能力位；父/子会话事件按路径分流。 */
function makeClient(opts?: { subagents?: SubagentSnapshot[]; childEvents?: unknown }) {
  const paths: string[] = [];
  const client = {
    httpFetch: vi.fn(async (path: string) => {
      paths.push(path);
      if (path === '/api/health') return { capabilities: ['subagent'] };
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: '父会话' };
      if (path === '/api/sessions/s-1/events?cursor=&limit=200') {
        return {
          items: [
            { ordinal: 1, kind: 'message', role: 1, text: '父会话消息', meta: null, createdAt: '2026-12-08T00:00:00Z' },
          ],
          nextCursor: null,
        };
      }
      if (path === '/api/sessions/c1/events?cursor=&limit=200') return opts?.childEvents ?? CHILD_EVENTS;
      if (path.endsWith('/subagents')) return opts?.subagents ?? [snap({})];
      if (path.endsWith('/approvals')) return { approvals: [] };
      if (path.endsWith('/goal')) return {};
      if (path === '/api/sessions/s-1/run') return { running: false };
      if (path.endsWith('/api/models')) return [];
      return null;
    }),
    sseFetch: vi.fn(() => Promise.resolve()),
  } as unknown as ApiClient;
  return { client, paths };
}

/** URL 探针：MemoryRouter 下断言 search 读写（?child= 同步语义）。 */
function LocationProbe() {
  const loc = useLocation();
  return <div data-testid="loc-probe">{loc.search}</div>;
}

function renderChat(client: ApiClient, initialEntry = '/sessions/s-1') {
  return render(
    <ApiClientProvider client={client}>
      <CapabilitiesProvider client={client}>
        <MemoryRouter initialEntries={[initialEntry]}>
          <Routes>
            <Route path="/sessions/:id" element={<ChatPage />} />
          </Routes>
          <LocationProbe />
        </MemoryRouter>
      </CapabilitiesProvider>
    </ApiClientProvider>,
  );
}

describe('ChatPage 子代理分屏', () => {
  it('opens_split_on_tools_click：点 activity 胶囊 Popover 行开右栏面板，URL 写 ?child=<快照 sessionId>', async () => {
    const { client } = makeClient();
    renderChat(client);
    // activity 胶囊经 capabilities+GET 回读装载出现（胶囊组重构批：消息流独立卡
    // 退役——分屏入口收口 composer 上沿胶囊行）
    await waitFor(() => expect(screen.getByTestId('subagent-activity-pill')).toBeInTheDocument());
    expect(screen.queryByTestId('subagent-panel')).toBeNull();
    // 点胶囊弹 Popover 行列表 → 点行开分屏（规格 4：点行 → 右侧分栏）
    fireEvent.click(screen.getByTestId('subagent-activity-pill'));
    await waitFor(() => expect(screen.getByTestId('subagent-activity-panel')).toBeInTheDocument());
    fireEvent.click(screen.getByTestId('subagent-activity-row'));
    // 右栏面板出现（头部名称来自快照），URL query 同步
    expect(screen.getByTestId('subagent-panel')).toBeInTheDocument();
    expect(screen.getByTestId('subagent-panel-name')).toHaveTextContent('调查员');
    await waitFor(() => expect(screen.getByTestId('loc-probe')).toHaveTextContent('?child=subagent-c1'));
    // 左栏父会话消息流仍在（分屏非替换）
    expect(screen.getByText('父会话消息')).toBeInTheDocument();
  });

  it('closes_split_and_clears_query：面板关闭钮回单栏，URL 移除 child', async () => {
    const { client } = makeClient();
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    // 刷新态直达分屏：面板挂载 + 子会话事件装载（剥前缀请求）
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    await waitFor(() => expect(screen.getByText('子代理报告全文：根因是版本冲突。')).toBeInTheDocument());
    // 关闭：面板撤除回单栏 + URL 清 query
    fireEvent.click(screen.getByTestId('subagent-panel-close'));
    await waitFor(() => expect(screen.queryByTestId('subagent-panel')).not.toBeInTheDocument());
    expect(screen.getByTestId('loc-probe')).toHaveTextContent('');
    // 左栏回满宽仍在
    expect(screen.getByText('父会话消息')).toBeInTheDocument();
  });

  it('restores_split_from_query：刷新态 ?child= 直达分屏——面板装载子会话流且请求剥前缀', async () => {
    const { client, paths } = makeClient();
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    // 子会话 events 请求剥 subagent- 前缀（带前缀 404 实证规避）
    expect(paths).toContain('/api/sessions/c1/events?cursor=&limit=200');
    // 子会话工具流 + 报告全文在面板内渲染（replayToItems 同管线）
    await waitFor(() => expect(screen.getByText('子代理报告全文：根因是版本冲突。')).toBeInTheDocument());
    // URL 刷新保持（query 原样保留）
    expect(screen.getByTestId('loc-probe')).toHaveTextContent('?child=subagent-c1');
  });

  it('panel_head_updates_with_snapshot：快照回读未完成时面板头兜底，快照就位后名称/状态刷新', async () => {
    // 刷新态快照回读慢半拍：面板先以兜底名挂载（URL 直达语义），快照回包后头部刷新
    const pending: Promise<unknown>[] = [];
    const httpFetch = vi.fn(async (path: string) => {
      if (path === '/api/health') return { capabilities: ['subagent'] };
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: '父会话' };
      if (path === '/api/sessions/s-1/events?cursor=&limit=200') return { items: [], nextCursor: null };
      if (path === '/api/sessions/c1/events?cursor=&limit=200') return CHILD_EVENTS;
      if (path.endsWith('/subagents')) {
        // 慢回包：面板先挂（兜底名），随后快照就位
        pending.push(
          new Promise((resolve) => setTimeout(() => resolve([snap({ status: 'running' })]), 30)),
        );
        return pending[pending.length - 1];
      }
      if (path.endsWith('/approvals')) return { approvals: [] };
      if (path.endsWith('/goal')) return {};
      if (path === '/api/sessions/s-1/run') return { running: false };
      if (path.endsWith('/api/models')) return [];
      return null;
    });
    const client = { httpFetch, sseFetch: vi.fn(() => Promise.resolve()) } as unknown as ApiClient;
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    // 面板先挂：兜底名（剥前缀 id）+ unknown 徽标
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    expect(screen.getByTestId('subagent-panel-name')).toHaveTextContent('c1');
    expect(screen.getByTestId('subagent-panel-status')).toHaveTextContent('unknown');
    // 快照回包：名称/运行中徽标/图标就位（面板域内断言——快照就位后父页卡片
    // 同步渲染，同名 testid 双挂载须 within 限定）
    await waitFor(() => expect(screen.getByTestId('subagent-panel-name')).toHaveTextContent('调查员'));
    const panel = within(screen.getByTestId('subagent-panel'));
    expect(panel.getByTestId('subagent-panel-status')).toHaveTextContent('运行中');
    expect(panel.getByTestId('subagent-status-icon')).toHaveAttribute('data-glyph', 'loader');
  });
});

describe('ChatPage 分屏分隔带拖拽调宽（追加批）', () => {
  const LS_KEY = 'adk-split-ratio';

  /** 容器几何 mock（jsdom 无布局——getBoundingClientRect 恒 0，拖拽算比不可用）：
   * 消息区 flex 容器 1000px 宽、左缘 0（手柄 x=400 → 右栏占比 60%）。 */
  function mockWrapRect(width = 1000): void {
    HTMLElement.prototype.getBoundingClientRect = function () {
      // 手柄/面板等其余元素回默认 0 矩形（只有 chat-split-wrap 参与算比）
      const el = this as HTMLElement;
      if (el.getAttribute('data-testid') === 'chat-split-wrap') {
        return {
          x: 0, y: 0, top: 0, left: 0, right: width, bottom: 600,
          width, height: 600, toJSON: () => ({}),
        } as DOMRect;
      }
      return {
        x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0,
        width: 0, height: 0, toJSON: () => ({}),
      } as DOMRect;
    };
  }

  afterEach(() => {
    localStorage.removeItem(LS_KEY);
    // 还原几何 mock（split 用例污染原型——后续测试文件恢复 jsdom 默认）
    HTMLElement.prototype.getBoundingClientRect = function () {
      return {
        x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0,
        width: 0, height: 0, toJSON: () => ({}),
      } as DOMRect;
    };
  });

  function panelWidth(): string {
    return (screen.getByTestId('subagent-panel') as HTMLElement).style.width;
  }

  function dragTo(clientX: number): void {
    const handle = screen.getByTestId('split-resize-handle');
    fireEvent.pointerDown(handle, { pointerId: 1, clientX: 420 });
    fireEvent.pointerMove(handle, { pointerId: 1, clientX });
    fireEvent.pointerUp(handle, { pointerId: 1, clientX });
  }

  it('resize_updates_width_and_persists：拖拽手柄实时改右栏占比，松手落 localStorage', async () => {
    mockWrapRect(1000);
    const { client } = makeClient();
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    // 默认 42%
    expect(panelWidth()).toBe('42%');
    // 拖到 clientX=400（容器 1000 宽、右缘 1000）→ 占比 60%
    dragTo(400);
    expect(panelWidth()).toBe('60%');
    expect(localStorage.getItem(LS_KEY)).toBe('60');
  });

  it('resize_clamps_ratio：超出 30%~60% 钳制', async () => {
    mockWrapRect(1000);
    const { client } = makeClient();
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    // 拖到手柄 x=900 → 算比 10% → 钳到 30%
    dragTo(900);
    expect(panelWidth()).toBe('30%');
    expect(localStorage.getItem(LS_KEY)).toBe('30');
    // 拖到手柄 x=-200 → 算比 120% → 钳到 60%
    dragTo(-200);
    expect(panelWidth()).toBe('60%');
    expect(localStorage.getItem(LS_KEY)).toBe('60');
  });

  it('ratio_persists_across_reload：刷新保持（localStorage 预置 → 挂载读预置值）', async () => {
    localStorage.setItem(LS_KEY, '55');
    mockWrapRect(1000);
    const { client } = makeClient();
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    expect(panelWidth()).toBe('55%');
  });
});
