// 审批等待态服务端恢复链（架构级断点修复）集成测试：
// 用户实测死锁链：ask_user 提问 → 刷新页面 → pendingApproval（SSE 内存态）丢失
// → 问题渲染成灰色"审批已处理"回放条 + 红色"失败"工具卡 → 无输入框 → 死锁。
// 修复面：GET /api/sessions/{id}/approvals 等待表重建交互卡（ask 可答 / shell 可
// 决）、与回放灰条去重、与 SSE 实时卡不双渲染、交互后从恢复列表移除。
import { render, screen, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { EventDto, SseEvent } from '@/api/types';

// jsdom 无布局引擎：滚动容器视口 stub（与 ChatPage.approval.test.tsx 同款手法）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
});

type SseHandler = (event: SseEvent) => void;

/** 等待表行（GET approvals 只读投影，对齐 routes::run::list_session_approvals）。 */
interface ApprovalRow {
  callId: string;
  tool: string;
  preview: string;
}

function makeClient(opts: { approvals?: ApprovalRow[]; events?: EventDto[] } = {}) {
  const calls: Array<{ path: string; json: unknown }> = [];
  const handlers: SseHandler[] = [];
  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    calls.push({ path, json: init?.json });
    if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
    if (path.includes('/events')) return { items: opts.events ?? [], nextCursor: null };
    if (path.endsWith('/approvals')) return { approvals: opts.approvals ?? [] };
    return null;
  });
  const sseFetch = vi.fn((_path: string, opts2: { onEvent: SseHandler }) => {
    handlers.push(opts2.onEvent);
    return Promise.resolve();
  });
  const client = {
    httpFetch,
    // 对齐真实实现：askAnswer 委托 httpFetch（请求断言复用同一 calls 面）
    askAnswer: (approvalId: string, answer: string) =>
      httpFetch('/api/ask-answer', { json: { approvalId, answer } }),
    sseFetch,
  } as unknown as ApiClient;
  return { client, calls, emit: (e: SseEvent) => handlers.forEach((h) => h(e)), sseFetch };
}

function renderChat(client: ApiClient) {
  render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1']}>
        <Routes>
          <Route path="/sessions/:id" element={<ChatPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

// 现状对齐：emit 经 useRunStream.start 注册的 onEvent 通道进入 reducer（与
// ChatPage.approval.test.tsx 同款手法）——仅用例 4 需要（实时卡优先裁决）
async function startRun() {
  const box = await screen.findByRole('textbox', { name: '消息输入框' });
  await userEvent.type(box, '开始');
  await userEvent.click(screen.getByRole('button', { name: '发送' }));
}

describe('ChatPage 审批等待态服务端恢复（刷新态）', () => {
  it('刷新态 ask_user 恢复卡可答：等待表项渲染输入框，提交走 ask-answer + 空文本 resume run，交互后收卡', async () => {
    const { client, calls, sseFetch } = makeClient({
      approvals: [
        { callId: 'call-ask-9', tool: 'ask_user', preview: '{"question":"几点开会？"}' },
      ],
    });
    renderChat(client);
    // 刷新态断点修复主断言：不发任何消息（无 SSE 通道），等待表 GET 挂载拉取后
    // 交互输入框即恢复——死锁链在此终结
    const box = await screen.findByRole('textbox', { name: '回答输入框' });
    expect(screen.getByText(/几点开会/)).toBeInTheDocument();
    await userEvent.type(box, '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => {
      const ask = calls.find((c) => c.path === '/api/ask-answer');
      // approvalId = 等待表 callId（与 SSE functionCallId/审批双寻址同键）
      expect(ask?.json).toEqual({ approvalId: 'call-ask-9', answer: '下午三点' });
    });
    // 回答成功 → 空文本 resume run（RESUME HELD CALLS 消费回填，与实时卡同链路）
    await waitFor(() => expect(sseFetch).toHaveBeenCalledTimes(1));
    // 交互后从恢复列表移除：卡片收起（问题文本与输入框消失）
    await waitFor(() => expect(screen.queryByText(/几点开会/)).not.toBeInTheDocument());
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
  });

  it('刷新态 shell 恢复卡可决：允许走 approve（零 UUID 占位 runId + callId 寻址）并收卡', async () => {
    const { client, calls } = makeClient({
      approvals: [
        { callId: 'call-sh-7', tool: 'shell', preview: '{"command":"rm -rf /tmp/x"}' },
      ],
    });
    renderChat(client);
    await screen.findByRole('button', { name: '允许执行' });
    expect(screen.getByText('rm -rf /tmp/x')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    await waitFor(() => {
      const approve = calls.find((c) =>
        c.path === '/api/runs/00000000-0000-0000-0000-000000000000/approve',
      );
      // 恢复卡无 runId：approve 路径 run_id 仅语义占位（服务端忽略），寻址键是
      // body.approvalId = 等待表 callId；remember 默认 false
      expect(approve?.json).toEqual({ approvalId: 'call-sh-7', approved: true, remember: false });
    });
    // 决策后从恢复列表移除（命令与按钮消失）
    await waitFor(() => expect(screen.queryByText('rm -rf /tmp/x')).not.toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '允许执行' })).not.toBeInTheDocument();
  });

  it('与回放条去重：同 callId 灰条隐藏、由恢复交互卡承载（不同 callId 灰条保留）', async () => {
    const { client } = makeClient({
      approvals: [{ callId: 'call-ask-9', tool: 'ask_user', preview: '{"question":"几点开会？"}' }],
      events: [
        // 已落库的 approval_requested 历史行（灰条来源）：一条与等待表同 callId、
        // 一条已结算无关项（灰条正常显示的对照组）
        {
          ordinal: 1n,
          kind: 'approval_requested',
          role: 3,
          text: 'ask_user',
          meta: { functionCallId: 'call-ask-9', args: { question: '几点开会？' } },
          inputTokens: null,
          outputTokens: null,
          createdAt: '2026-01-01T00:00:00Z',
        },
        {
          ordinal: 2n,
          kind: 'approval_requested',
          role: 3,
          text: 'shell',
          meta: { functionCallId: 'fc-settled', args: { command: 'ls /tmp' } },
          inputTokens: null,
          outputTokens: null,
          createdAt: '2026-01-01T00:00:01Z',
        },
      ],
    });
    renderChat(client);
    // 同 callId 灰条升级为可交互卡：等待表项挂载后灰条隐藏 + 输入框出现
    await screen.findByRole('textbox', { name: '回答输入框' });
    await waitFor(() => {
      const rows = screen.getAllByTestId('approval-replay-row');
      // call-ask-9 灰条已隐藏（仅剩无关已结算项）；"审批已处理"语义不误伤
      expect(rows).toHaveLength(1);
      expect(rows[0]).toHaveTextContent('ls /tmp');
    });
  });

  it('与 SSE 实时卡不双渲染：同 callId 实时卡优先（新鲜 preview 与真实 runId 寻址）', async () => {
    const { client, calls, emit } = makeClient({
      approvals: [
        { callId: 'call-live-1', tool: 'shell', preview: '{"command":"echo stale"}' },
      ],
    });
    renderChat(client);
    await startRun();
    emit({ type: 'run_started', runId: 'r-9' });
    emit({
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-live-1',
      tool: 'shell',
      preview: '{"command":"echo live"}',
    } as SseEvent);
    await waitFor(() => expect(screen.getByText('echo live')).toBeInTheDocument());
    // 同一 callId 双通道数据并存：合并裁决只渲染一张交互卡（实时卡优先——
    // 恢复项被剔除，等待表 preview 不露出）
    expect(screen.queryByText('echo stale')).not.toBeInTheDocument();
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    await waitFor(() => {
      const approve = calls.find((c) => c.path === '/api/runs/r-9/approve');
      // 实时卡带真实 runId（恢复卡才用零 UUID 占位）
      expect(approve?.json).toEqual({ approvalId: 'call-live-1', approved: true, remember: false });
    });
    await waitFor(() => expect(screen.queryByText('echo live')).not.toBeInTheDocument());
  });

  it('拉取时机：挂载拉一次；run 结束（run_finished）后补拉等待表（浮现新挂起项）', async () => {
    const { client, emit } = makeClient({
      approvals: [{ callId: 'call-live-1', tool: 'shell', preview: '{"command":"echo hi"}' }],
    });
    renderChat(client);
    await startRun();
    // 挂载已拉一次；run_started（runEnded true→false）不重复拉
    emit({ type: 'run_started', runId: 'r-9' });
    await waitFor(() =>
      expect(
        (client.httpFetch as unknown as ReturnType<typeof vi.fn>).mock.calls.filter(
          (c: unknown[]) => String(c[0]).endsWith('/approvals'),
        ),
      ).toHaveLength(1),
    );
    // run 结束（runEnded false→true）补拉一次——resume 消费决定后等待表可能浮现
    // 新挂起项（连续审批场景），恢复卡自动续上
    emit({ type: 'run_finished', runId: 'r-9' });
    await waitFor(() =>
      expect(
        (client.httpFetch as unknown as ReturnType<typeof vi.fn>).mock.calls.filter(
          (c: unknown[]) => String(c[0]).endsWith('/approvals'),
        ),
      ).toHaveLength(2),
    );
  });
});

// ---------------------------------------------------------------------------
// 活跃 run 刷新恢复订阅（脱管终结）：运行态查询 running → 挂 GET run/stream 续流
// + 运行中 UI 恢复 + 增量续流 + 终态回 idle；无活跃 run 不挂流
// ---------------------------------------------------------------------------
describe('ChatPage 活跃 run 刷新恢复订阅', () => {
  it('运行中刷新：运行态查询恢复挂流 + 运行中 UI + 增量续流 + 终态回 idle', async () => {
    // 直接构造带 /run 运行态查询的 client（makeClient 未知路径返回 null → running falsy）
    const calls: Array<{ path: string; json: unknown }> = [];
    const handlers: SseHandler[] = [];
    const httpFetch = vi.fn(async (path: string) => {
      calls.push({ path, json: undefined });
      if (path === '/api/sessions/s-1/run') return { running: true, runId: 'r-7' };
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
      if (path.includes('/events')) return { items: [], nextCursor: null };
      if (path.endsWith('/approvals')) return { approvals: [] };
      if (path.endsWith('/goal')) return {};
      if (path.endsWith('/subagents')) return [];
      return null;
    });
    const sseFetch = vi.fn((_path: string, opts2: { onEvent: SseHandler }) => {
      handlers.push(opts2.onEvent);
      return Promise.resolve();
    });
    const client = { httpFetch, sseFetch } as unknown as ApiClient;

    renderChat(client);
    // 恢复流挂载：GET /run/stream（无请求体 = GET 版 Authorization 头通道）
    await waitFor(() => expect(sseFetch).toHaveBeenCalledTimes(1));
    expect((sseFetch.mock.calls[0] as unknown[])[0]).toBe('/api/sessions/s-1/run/stream');
    // 运行中 UI 态恢复（run_started 本地补状态机）：打断/插入指示替代发送
    expect(await screen.findByRole('button', { name: '打断' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '插入指示' })).toBeInTheDocument();
    // 增量续流：挂流后 delta 进入消息流（合帧后渲染）
    await act(async () => {
      handlers.forEach((h) => h({ type: 'text_delta', delta: '刷新后的增量' } as SseEvent));
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(screen.getByText('刷新后的增量')).toBeInTheDocument());
    // 终态帧：回 idle（发送按钮回归、打断消失）
    await act(async () => {
      handlers.forEach((h) => h({ type: 'run_finished', runId: 'r-7' } as SseEvent));
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '发送' })).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '打断' })).not.toBeInTheDocument();
  });

  it('无活跃 run：运行态查询 running=false 后不挂恢复流（空流语义由服务端兜底）', async () => {
    const httpFetch = vi.fn(async (path: string) => {
      if (path === '/api/sessions/s-1/run') return { running: false };
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
      if (path.includes('/events')) return { items: [], nextCursor: null };
      if (path.endsWith('/approvals')) return { approvals: [] };
      if (path.endsWith('/goal')) return {};
      if (path.endsWith('/subagents')) return [];
      return null;
    });
    const sseFetch = vi.fn(() => Promise.resolve());
    const client = { httpFetch, sseFetch } as unknown as ApiClient;
    renderChat(client);
    await waitFor(() =>
      expect(
        (httpFetch.mock.calls as unknown[][]).some((c) => c[0] === '/api/sessions/s-1/run'),
      ).toBe(true),
    );
    // 给挂流异步链完成机会后断言未挂流
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(sseFetch).not.toHaveBeenCalled();
  });
});
