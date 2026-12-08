import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient, ApiError } from '@/api/client';
import type { SseEvent } from '@/api/types';

// jsdom 无布局引擎：滚动容器视口 stub（TanStack Virtual 首次量测会把视口裁成 0 高，
// 与 ChatPage.test.tsx 同款手法；仅本文件生效）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
});

type SseHandler = (event: SseEvent) => void;

function makeClient(opts: { approveReject?: boolean } = {}) {
  const calls: Array<{ path: string; json: unknown }> = [];
  const handlers: SseHandler[] = [];
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
      if (path.includes('/events')) return { items: [], nextCursor: null };
      // run 已结束竞态：后端 200 + 4101 顶层 ErrorEnvelope 幂等回执（routes::run
      // run_not_active_receipt），httpFetch 按 code!==0 归一为 ApiError 抛出
      if (opts.approveReject && path.includes('/approve')) {
        throw new ApiError(
          { code: 4101, message: 'run 已结束，审批已幂等丢弃', detail: null, traceId: '' },
          200,
        );
      }
      return null;
    }),
    sseFetch: vi.fn((_path: string, opts2: { onEvent: SseHandler }) => {
      handlers.push(opts2.onEvent);
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  return { client, calls, emit: (e: SseEvent) => handlers.forEach((h) => h(e)) };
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

// 现状对齐：emit 经 useRunStream.start 注册的 onEvent 通道进入 reducer，无在途 run 时
// 通道为空——先发送一条消息建立流通道再注入事件（与 ChatPage.test.tsx 同款手法）
async function startRun() {
  const box = await screen.findByRole('textbox', { name: '消息输入框' });
  await userEvent.type(box, '开始');
  await userEvent.click(screen.getByRole('button', { name: '发送' }));
}

describe('ChatPage 审批集成（交互生命周期单卡）', () => {
  it('approval_requested 落交互卡（pending 形态），允许后以 callId 寻址 POST approve 并乐观落定已允许', async () => {
    const { client, calls, emit } = makeClient();
    renderChat(client);
    await startRun();
    emit({ type: 'run_started', runId: 'r-9' });
    emit({
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-x1',
      tool: 'shell',
      preview: '危险命令',
      suggestions: [
        { tokens: ['danger'], runsScripts: false },
        { tokens: ['danger', 'cmd'], runsScripts: false },
      ],
    } as SseEvent);
    await waitFor(() => expect(screen.getByText(/危险命令/)).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    await waitFor(() => {
      const approve = calls.find((c) => c.path === '/api/runs/r-9/approve');
      // 终审 F1：approvalId 填 SSE functionCallId（审批寻址统一键，与桥登记 pending
      // 同键；修复前以 runId 寻址 → 后端查无 pending → 4101 假回执 → 桥超时 Deny）。
      // 直点允许未展开记住面板 = 不记（无 remember 键——后端联动批 1 结构化粒度）
      expect(approve?.json).toEqual({ approvalId: 'call-x1', approved: true });
    });
    // 乐观落定（决定回显）：按钮消失、卡面切已允许摘要（同卡生命周期——不再收起丢上下文）
    await waitFor(() => expect(screen.getByText('已允许')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '允许执行' })).not.toBeInTheDocument();
  });

  it('勾选"记住该规则"后允许：approve 请求附 remember=true', async () => {
    const { client, calls, emit } = makeClient();
    renderChat(client);
    await startRun();
    emit({ type: 'run_started', runId: 'r-9' });
    emit({
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-x1',
      tool: 'shell',
      preview: '危险命令',
      suggestions: [
        { tokens: ['danger'], runsScripts: false },
        { tokens: ['danger', 'cmd'], runsScripts: false },
      ],
    } as SseEvent);
    await waitFor(() => expect(screen.getByText(/危险命令/)).toBeInTheDocument());
    // 后端联动批 1 粒度面板：展开 → 缺省首档建议 → 切会话级 → 允许携带粒度请求
    await userEvent.click(screen.getByTestId('remember-toggle'));
    const panel = screen.getByTestId('remember-panel');
    const scopeRadios = panel.querySelectorAll('input[type="radio"][name^="rs-"]');
    await userEvent.click(scopeRadios[1] ?? panel);
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    await waitFor(() => {
      const approve = calls.find((c) => c.path === '/api/runs/r-9/approve');
      // 结构化粒度（rememberTokens/rememberScope）→ 后端 offered-only 复核后落
      // 作用域规则（下次同类前缀命令免审批卡）
      expect(approve?.json).toEqual({
        approvalId: 'call-x1',
        approved: true,
        rememberTokens: ['danger'],
        rememberScope: 'session',
      });
    });
    await waitFor(() => expect(screen.getByText('已允许')).toBeInTheDocument());
  });

  it('拒绝决策发送 approved:false；4101 幂等回执仍保持已拒绝摘要（防重复审批）', async () => {
    const { client, calls, emit } = makeClient({ approveReject: true });
    renderChat(client);
    await startRun();
    emit({ type: 'run_started', runId: 'r-9' });
    emit({
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-x1',
      tool: 'shell',
      preview: '危险命令',
      suggestions: [],
    } as SseEvent);
    await waitFor(() => expect(screen.getByText(/危险命令/)).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    await waitFor(() => {
      const approve = calls.find((c) => c.path === '/api/runs/r-9/approve');
      // deny 方向不携带粒度请求；remember 字段后端忽略
      expect(approve?.json).toEqual({ approvalId: 'call-x1', approved: false });
    });
    // 4101 幂等语义 UI 反馈：决策已送出即落定已拒绝摘要，按钮不恢复（防重复审批）
    await waitFor(() => expect(screen.getByText('已拒绝')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '拒绝' })).not.toBeInTheDocument();
  });

  it('context_usage 更新 composer 容量圆环（顶栏条已挪 composer 工具行——审计 P2 位置对齐）', async () => {
    const { client, emit } = makeClient();
    renderChat(client);
    await startRun();
    // wire 生成物 context_usage 为 bigint；reducer 内 Number() 归一后圆环消费
    emit({ type: 'context_usage', used: 1000n, window: 4000n, breakdown: [] });
    // 容量数据到达即渲染圆环指示器（数字在悬停面板内——圆环本体无文字）
    await waitFor(() => expect(screen.getByTestId('usage-indicator')).toBeInTheDocument());
  });
});
