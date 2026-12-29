// 审批策略四档快切集成（ChatPage 装配面）：点档 → onControlChange → PATCH settings
// 全字段替换 → 成功 toast + reload 后触发器回显新档；PATCH 失败 → 错误 toast 透出 +
// 不 reload——快切受控回显原档即天然回退。词表=APPROVAL_QUICK_TIERS（Backend 已
// 定案：ask_when_needed/accept_edits/auto_approve/full_access，定案变更单点改常量表）。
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
 *  服务端 200 接受+reload 后新值可见）；false 时拒绝（模拟保存失败——四档定案后
 *  UI 已无法产生白名单外值，本桩为通用保存失败语义：网络中断/5xx 同落点）。 */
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
        if (!opts.patchOk) throw new Error('网络中断');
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

  it('点「完全访问」（定案值 full_access）→ PATCH 200 全字段替换携带枚举值，成功 toast + reload 回显新档', async () => {
    const { client, patchCalls } = makeClient({ patchOk: true });
    renderChat(client);
    const trigger = await screen.findByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-full_access'));
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    const body = patchCalls[0] as { settings: Record<string, unknown> };
    // 定案枚举值原样写入 settings.approvalPolicy（原 400→回退路径翻转为 200 生效）
    expect(body.settings.approvalPolicy).toBe('full_access');
    // 全字段替换：现字段随行（thinkingLevel 不丢——PATCH 语义为整对象替换）
    expect(body.settings.thinkingLevel).toBe('medium');
    // 成功 toast + reload 后快切回显新档（受控值跟随 effective）
    await waitFor(() => expect(screen.getByText('会话设置已更新')).toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('完全访问'),
    );
  });

  it('四档点选全走通：逐档 PATCH 200 + 回显（请求批准/接受编辑/替我批准/完全访问）', async () => {
    const { client, patchCalls } = makeClient({ patchOk: true });
    renderChat(client);
    const trigger = () => screen.getByTestId('composer-approval-menu-trigger');
    const clickTier = async (testid: string) => {
      await userEvent.click(trigger());
      await userEvent.click(screen.getByTestId(testid));
    };
    await waitFor(() => expect(trigger()).toHaveTextContent('请求批准'));
    await clickTier('composer-approval-menu-item-accept_edits');
    await waitFor(() => expect(trigger()).toHaveTextContent('接受编辑'));
    await clickTier('composer-approval-menu-item-auto_approve');
    await waitFor(() => expect(trigger()).toHaveTextContent('替我批准'));
    await clickTier('composer-approval-menu-item-full_access');
    await waitFor(() => expect(trigger()).toHaveTextContent('完全访问'));
    await clickTier('composer-approval-menu-item-ask_when_needed');
    await waitFor(() => expect(trigger()).toHaveTextContent('请求批准'));
    // 四笔 PATCH 枚举值与档位一一对应（后三档=定案新域，reload 回显全跟随）
    const values = patchCalls.map(
      (c) => (c as { settings: { approvalPolicy: string } }).settings.approvalPolicy,
    );
    expect(values).toEqual(['accept_edits', 'auto_approve', 'full_access', 'ask_when_needed']);
    // 成功 toast 至少一笔在场（四笔叠堆——reduced-motion 下 toast 常驻，禁单元素查询）
    await waitFor(() =>
      expect(screen.queryAllByText('会话设置已更新').length).toBeGreaterThanOrEqual(1),
    );
  });

  it('PATCH 失败：错误 toast 透出、不 reload——触发器回显原档（受控回退不炸 UI；白名单外 400 场景定案后 UI 不可达，本例为通用保存失败语义）', async () => {
    const { client, patchCalls } = makeClient({ patchOk: false });
    renderChat(client);
    const trigger = await screen.findByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-full_access'));
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    // 错误 toast 透出（保存失败语义经 msg.error 透传）
    await waitFor(() => expect(screen.getByText('网络中断')).toBeInTheDocument());
    // 成功 toast 不出现；不 reload → 回显原档（无乐观更新，天然回退）
    expect(screen.queryByText('会话设置已更新')).not.toBeInTheDocument();
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('请求批准');
  });
});
