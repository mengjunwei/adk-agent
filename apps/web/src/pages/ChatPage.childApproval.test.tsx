// ChatPage 子任务审批透传判别测试（item 337 B2/B1）：
// 1. 胶囊 waitingForHuman 行「去处理」入口 → 打开子会话分屏（URL ?child=）；
// 2. 分屏面板审批卡：子会话等待表（GET approvals）标注升级可操作 pending，
//    「允许执行」POST /api/runs/{占位}/approve（approvalId 寻址——零新后端），
//    决定回显落 settled（乐观落定 parity），等待表行即行消账。
// 断言纪律与既有 ChatPage 测试一致：mock client 短路、中文文案、testid 寻址。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeAll, afterEach, describe, expect, it, vi } from 'vitest';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { ApiClient } from '@/api/client';
import type { EventDto, SubagentSnapshot } from '@/api/types';

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

afterEach(() => {
  cleanup();
  localStorage.clear();
});

function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'waitingForHuman',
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

function dto(
  ordinal: number,
  kind: string,
  role: number | null,
  text: string | null,
  meta: unknown = null,
): EventDto {
  return {
    ordinal: BigInt(ordinal),
    kind,
    role,
    text,
    meta: meta as EventDto['meta'],
    inputTokens: null,
    outputTokens: null,
    createdAt: `2026-12-08T00:00:0${ordinal}Z`,
  };
}

/** 子会话事件：shell 调用（业务行）+ 审批行（无 result——replay 落 held 交互卡）。 */
const CHILD_EVENTS = {
  items: [
    dto(1, 'message', 1, '调查依赖问题'),
    dto(2, 'tool_call', 4, 'shell', { callId: 'call-1', args: { command: 'npm test' } }),
    dto(3, 'approval_requested', 4, 'shell', { functionCallId: 'call-1' }),
  ],
  nextCursor: '3',
};

interface HttpRec {
  path: string;
  init?: { json?: unknown; method?: string };
}

function makeClient(opts?: { approvals?: unknown[]; status?: string }) {
  const calls: HttpRec[] = [];
  const httpFetch = vi.fn(async (path: string, init?: HttpRec['init']) => {
    calls.push({ path, init });
    if (path === '/api/health') return { capabilities: ['subagent'] };
    if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: '父会话', teamId: 't-1' };
    if (path === '/api/sessions/s-1/events?cursor=&limit=200')
      return {
        items: [dto(1, 'message', 1, '用子代理调研一下')],
        nextCursor: '1',
      };
    if (path === '/api/sessions/s-1/events?cursor=1&limit=200')
      return { items: [], nextCursor: '1' };
    if (path === '/api/sessions/c1/events?cursor=&limit=200') return CHILD_EVENTS;
    if (path === '/api/sessions/c1/events?cursor=3&limit=200')
      return { items: [], nextCursor: '3' };
    if (path === '/api/sessions/s-1/subagents')
      return [snap({ status: opts?.status ?? 'waitingForHuman' })];
    if (path === '/api/sessions/c1/approvals') return { approvals: opts?.approvals ?? [] };
    if (path === '/api/sessions/s-1/approvals') return { approvals: [] };
    if (path.endsWith('/approve')) return { code: 0, message: 'ok', data: {} };
    if (path.endsWith('/goal')) return {};
    if (path === '/api/sessions/s-1/run') return { running: false };
    if (path.endsWith('/api/models')) return [];
    return null;
  });
  const client = { httpFetch, sseFetch: vi.fn(() => Promise.resolve()) } as unknown as ApiClient;
  return { client, calls };
}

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

describe('ChatPage 子任务审批透传（item 337 B1 入口 + B2 面板卡）', () => {
  it('goto_entry_opens_split：胶囊停靠行「去处理」→ 打开子会话分屏（?child=）+ 面板等待表拉取', async () => {
    const { client, calls } = makeClient();
    renderChat(client);
    // 停靠审批计入活跃（B1）——胶囊主文案「活跃中 1」
    await waitFor(() => expect(screen.getByTestId('subagent-activity-pill')).toBeInTheDocument());
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('活跃中 1');
    fireEvent.click(screen.getByTestId('subagent-activity-pill'));
    await waitFor(() => expect(screen.getByTestId('subagent-activity-panel')).toBeInTheDocument());
    // waitingForHuman 行显式「去处理」入口（不再是只有状态文案的哑行）
    const goto = screen.getByTestId('subagent-goto-btn');
    expect(goto).toHaveTextContent('去处理');
    fireEvent.click(goto);
    // 分屏打开（URL 写 ?child=）+ 面板头状态「等待人工」
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    expect(screen.getByTestId('loc-probe')).toHaveTextContent('?child=subagent-c1');
    await waitFor(() =>
      expect(screen.getByTestId('subagent-panel-status')).toHaveTextContent('等待人工'),
    );
    // 子会话等待表拉取（剥前缀寻址）
    expect(calls.some((c) => c.path === '/api/sessions/c1/approvals')).toBe(true);
  });

  it('panel_approval_card_decides：停靠面板审批卡升级可操作 pending，「允许执行」POST approve（approvalId 寻址）+ 决定回显', async () => {
    const { client, calls } = makeClient({
      approvals: [
        { requestId: 'r1', callId: 'call-1', tool: 'shell', preview: '{"command":"npm test"}' },
      ],
    });
    renderChat(client, '/sessions/s-1?child=subagent-c1');
    await waitFor(() => expect(screen.getByTestId('subagent-panel')).toBeInTheDocument());
    // 子会话流回放：shell 审批调用落交互卡，等待表标注升级 pending（可操作）
    const panel = within(screen.getByTestId('subagent-panel'));
    await waitFor(() => expect(panel.getAllByTestId('interaction-card').length).toBeGreaterThan(0));
    // 升级 pending 后按钮组就位（等待表回包前卡是 held 相位——查询须等待升级，
    // 升级重挂后旧元素引用作废，全程用 panel 活查询）
    await waitFor(() => expect(panel.getByText('允许执行')).toBeInTheDocument());
    expect(panel.getByText('拒绝')).toBeInTheDocument();
    // 允许执行 → POST /api/runs/{占位}/approve（路径占位、body.approvalId 寻址）
    fireEvent.click(panel.getByText('允许执行'));
    await waitFor(() => {
      const post = calls.find((c) => c.path.endsWith('/approve'));
      expect(post).toBeTruthy();
      expect((post?.init?.json as { approvalId?: string }).approvalId).toBe('call-1');
      expect((post?.init?.json as { approved?: boolean }).approved).toBe(true);
    });
    // 决定回显：卡落 settled「已允许」（乐观落定 parity——真实终局由 resume 回执收口）
    await waitFor(() => expect(panel.getByText('已允许')).toBeInTheDocument());
  });
});
