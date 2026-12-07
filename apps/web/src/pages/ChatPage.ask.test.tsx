import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient, ApiError } from '@/api/client';
import type { SseEvent } from '@/api/types';

// jsdom 无布局引擎：滚动容器视口 stub（与 ChatPage.approval.test.tsx 同款手法；仅本文件生效）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
});

type SseHandler = (event: SseEvent) => void;

function makeClient(opts: { askIdempotent?: boolean; askFail?: boolean } = {}) {
  const calls: Array<{ path: string; json: unknown }> = [];
  const handlers: SseHandler[] = [];
  const httpFetch = vi.fn(async (path: string, init?: { json?: unknown }) => {
    calls.push({ path, json: init?.json });
    if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
    if (path.includes('/events')) return { items: [], nextCursor: null };
    // ask-answer 幂等回执：后端 200 + 4101 顶层 ErrorEnvelope（run_not_active_receipt），
    // httpFetch 按 code!==0 归一 ApiError 抛出——前端按成功收卡防重复提交
    if (path === '/api/ask-answer' && opts.askIdempotent) {
      throw new ApiError(
        { code: 4101, message: 'run 已结束，回答已幂等丢弃', detail: null, traceId: '' },
        200,
      );
    }
    // 网络类错误（非幂等）：抛回 ApprovalCard 回退可编辑态
    if (path === '/api/ask-answer' && opts.askFail) {
      throw new ApiError({ code: 9001, message: '网络断开', detail: null, traceId: '' }, 0);
    }
    return null;
  });
  const sseFetch = vi.fn((_path: string, opts2: { onEvent: SseHandler }) => {
    handlers.push(opts2.onEvent);
    return Promise.resolve();
  });
  const client = {
    httpFetch,
    // 对齐真实实现：askAnswer 委托 httpFetch（请求体收集复用同一 calls 面）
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

// 现状对齐：先发送一条消息建立流通道再注入事件（与 ChatPage.approval.test.tsx 同款手法）
async function startRun() {
  const box = await screen.findByRole('textbox', { name: '消息输入框' });
  await userEvent.type(box, '开始');
  await userEvent.click(screen.getByRole('button', { name: '发送' }));
}

function emitAskRequested(emit: (e: SseEvent) => void) {
  emit({ type: 'run_started', runId: 'r-9' });
  emit({
    type: 'approval_requested',
    runId: 'r-9',
    functionCallId: 'call-ask-1',
    tool: 'ask_user',
    preview: '{"question":"周三几点开会？"}',
  } as SseEvent);
}

describe('ChatPage ask_user 文本回答集成（goal P2，交互生命周期单卡）', () => {
  it('ask 类交互卡渲染文本输入，提交以 callId 寻址 POST /api/ask-answer 并乐观落定答案回显（不走 approve）', async () => {
    const { client, calls, emit, sseFetch } = makeClient();
    renderChat(client);
    await startRun();
    emitAskRequested(emit);
    await waitFor(() => expect(screen.getByText(/周三几点开会/)).toBeInTheDocument());
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => {
      const ask = calls.find((c) => c.path === '/api/ask-answer');
      // 对齐 wire::dto::AskAnswerRequest{approvalId, answer}（camelCase）；approvalId
      // 填 SSE functionCallId（双寻址 call_id 优先，与 approve 流统一键口径）
      expect(ask?.json).toEqual({ approvalId: 'call-ask-1', answer: '下午三点' });
    });
    // ask 类 pending 不走 approve 路径（approve/deny 通道仅 shell 类审批）
    expect(calls.find((c) => c.path === '/api/runs/r-9/approve')).toBeUndefined();
    // 恢复 run 与 approve 分支对称（流程测试修正）：提交回答成功即发空文本
    // resume run（RESUME HELD CALLS 重派挂起调用）——run 流 = startRun 一次 +
    // resume 一次（恢复轮无订阅者会静默脱管：回答后模型回复永不实时显示）
    expect(sseFetch).toHaveBeenCalledTimes(2);
    // 乐观落定（答案回显）：输入框与提交按钮消失，卡面切「提问 → 回答」摘要
    await waitFor(() => expect(screen.getByTestId('interaction-answer')).toHaveTextContent('下午三点'));
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '提交回答' })).not.toBeInTheDocument();
    expect(screen.getByText(/周三几点开会/)).toBeInTheDocument();
  });

  it('4101 幂等回执仍乐观落定防重复提交（对齐 approve 流幂等 UI 口径）', async () => {
    const { client, calls, emit } = makeClient({ askIdempotent: true });
    renderChat(client);
    await startRun();
    emitAskRequested(emit);
    await waitFor(() => expect(screen.getByText(/周三几点开会/)).toBeInTheDocument());
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    expect(calls.find((c) => c.path === '/api/ask-answer')).toBeDefined();
    await waitFor(() =>
      expect(screen.getByTestId('interaction-answer')).toHaveTextContent('下午三点'),
    );
    expect(screen.queryByRole('button', { name: '提交回答' })).not.toBeInTheDocument();
  });

  it('网络类错误回退可编辑态并提示（卡片不落定，可重试）', async () => {
    const { client, emit } = makeClient({ askFail: true });
    renderChat(client);
    await startRun();
    emitAskRequested(emit);
    await waitFor(() => expect(screen.getByText(/周三几点开会/)).toBeInTheDocument());
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => expect(screen.getByText('提交失败，请重试')).toBeInTheDocument());
    expect(screen.getByText(/周三几点开会/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '提交回答' })).toBeEnabled();
  });

  it('拒绝回答：固定文案走 /api/ask-answer（declined 标记 denied 落定——卡面「已拒绝回答」灰显）', async () => {
    const { client, calls, emit, sseFetch } = makeClient();
    renderChat(client);
    await startRun();
    emitAskRequested(emit);
    await waitFor(() => expect(screen.getByText(/周三几点开会/)).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '拒绝回答' }));
    await waitFor(() => {
      const ask = calls.find((c) => c.path === '/api/ask-answer');
      // 拒绝方向同通道同键（approvalId=callId），answer 为固定文案（后端 approve
      // 语义注入模型——模型语义可接受）
      expect(ask?.json).toEqual({
        approvalId: 'call-ask-1',
        answer: '（用户选择不回答此问题）',
      });
    });
    // denied 落定灰显摘要（固定文案不回显——卡面出「已拒绝回答」）
    await waitFor(() => expect(screen.getByTestId('interaction-answer')).toHaveTextContent('已拒绝回答'));
    expect(screen.queryByRole('button', { name: /提交回答|拒绝回答/ })).not.toBeInTheDocument();
    // 恢复 run 对称（空文本 resume 消费回填）
    expect(sseFetch).toHaveBeenCalledTimes(2);
  });
});
