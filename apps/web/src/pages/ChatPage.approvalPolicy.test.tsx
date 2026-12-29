// 审批策略四档快切集成（ChatPage 装配面）：点档 → onControlChange → PATCH settings
// 全字段替换 → 成功 toast + reload 后触发器回显新档；服务端拒绝（草拟枚举值未定稿
// 400）→ 错误 toast 透出 + 不 reload——快切受控回显原档即天然回退。词表=
// APPROVAL_QUICK_TIERS（草拟值以 Backend 交付为准联调，定稿后单点改常量表）。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeAll, afterEach, describe, expect, it, vi } from 'vitest';
import { App as AntdApp, ConfigProvider } from 'antd';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import type { SseEvent } from '@/api/types';

// jsdom 无布局引擎：TanStack Virtual 首次量测把视口裁成 0 高 → 消息不渲染；jsdom
// 未实现滚动语义。与 ChatPage.test.tsx 同款桩（仅本文件生效）。
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

type SseHandler = (event: SseEvent) => void;

const BASE_SESSION = {
  id: 's-1',
  title: '测试会话',
  teamId: 't-1',
  modelId: null,
  settings: {
    modelId: null,
    providerId: '',
    taskType: null,
    thinkingLevel: 'medium',
    approvalPolicy: 'ask_when_needed',
    sandboxMode: null,
  },
  effectiveThinkingLevel: 'medium',
  effectiveApprovalPolicy: 'ask_when_needed',
};

/** PATCH 行为可编排的 client：ok=true 时回包前把生效值/显式值改写为提交档（模拟
 *  服务端接受+reload 后新值可见）；false 时拒绝（模拟草拟枚举值 400——Backend
 *  枚举定稿前 2/4 档的真实落点）。 */
function makeClient(opts: { patchOk: boolean }) {
  const session: Record<string, unknown> = {
    ...BASE_SESSION,
    settings: { ...BASE_SESSION.settings },
  };
  const patchCalls: unknown[] = [];
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { method?: string; json?: unknown }) => {
      if (path.endsWith('/api/sessions/s-1') && init?.method === 'PATCH') {
        patchCalls.push(init.json);
        if (!opts.patchOk) throw new Error('非法 approvalPolicy：bypass_all（400）');
        const settings = (init.json as { settings: Record<string, unknown> }).settings;
        session.settings = settings;
        session.effectiveApprovalPolicy = settings.approvalPolicy;
        return null;
      }
      if (path.endsWith('/api/sessions/s-1')) return session;
      if (path.includes('/events')) return { items: [], nextCursor: null };
      if (path.includes('/api/teams/') && path.endsWith('/models')) return [];
      return null;
    }),
    listProviders: vi.fn(async () => []),
    sseFetch: vi.fn((_path: string, o: { json: unknown; onEvent: SseHandler }) => {
      void o;
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  return { client, patchCalls };
}

function renderChat(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/sessions/:id" element={<ChatPage />} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('ChatPage 审批策略四档快切（集成）', () => {
  afterEach(() => {
    resetFeedback();
  });

  it('点「完全访问」（草拟值）→ PATCH 全字段替换携带枚举值，成功 toast + reload 回显新档', async () => {
    const { client, patchCalls } = makeClient({ patchOk: true });
    renderChat(client);
    const trigger = await screen.findByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-bypass_all'));
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    const body = patchCalls[0] as { settings: Record<string, unknown> };
    // 草拟枚举值原样写入 settings.approvalPolicy
    expect(body.settings.approvalPolicy).toBe('bypass_all');
    // 全字段替换：现字段随行（thinkingLevel 不丢——PATCH 语义为整对象替换）
    expect(body.settings.thinkingLevel).toBe('medium');
    // 成功 toast + reload 后快切回显新档（受控值跟随 effective）
    await waitFor(() => expect(screen.getByText('会话设置已更新')).toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('完全访问'),
    );
  });

  it('服务端拒绝草拟值（400）：错误 toast 透出、不 reload——触发器回显原档（受控回退不炸 UI）', async () => {
    const { client, patchCalls } = makeClient({ patchOk: false });
    renderChat(client);
    const trigger = await screen.findByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-bypass_all'));
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    // 错误 toast 透出（服务端拒绝语义经 msg.error 透传）
    await waitFor(() =>
      expect(screen.getByText('非法 approvalPolicy：bypass_all（400）')).toBeInTheDocument(),
    );
    // 成功 toast 不出现；不 reload → 回显原档（无乐观更新，天然回退）
    expect(screen.queryByText('会话设置已更新')).not.toBeInTheDocument();
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('请求批准');
  });
});
