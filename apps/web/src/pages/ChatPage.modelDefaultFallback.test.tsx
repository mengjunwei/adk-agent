// 模型快切「默认模型」回退语义（item 218 F1 回归）：点占位 → ChatPage 解析团队
// 默认锚模型（isDefault）显式绑定 PATCH——发出的 settings.modelId/providerId 均为
// 有效值（不再有 null 双清毒化：providerId:null 经后端 merge 直穿落库 → wire
// SessionSettings 反序列化失败 → dto.settings 静默 null → 后续控件 PATCH 以
// EMPTY_SETTINGS 兜底发 providerId:"" → 防探测门 404 恒拒绝）。验收口径=回退后
// settings JSON 干净（可反序列化）、后续控件 PATCH 仍 200 成功路径；毒化存量
// 会话（GET settings=null 形态）该笔 PATCH 覆盖 null 键即自愈；无锚团队安全
// 跳过不发包。Composer 契约（点占位回调带 null）由 Composer.test.tsx 既有用例钉守。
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

const MODELS = [
  {
    id: 'm-def',
    providerId: 'p-1',
    modelKey: 'anchor',
    displayName: '默认锚模型',
    capabilities: { contextWindow: 200000, thinking: true, vision: true, maxOutput: 8192 },
    isDefault: true,
  },
  {
    id: 'm-other',
    providerId: 'p-2',
    modelKey: 'other',
    displayName: '其他模型',
    capabilities: { contextWindow: 200000, thinking: true, vision: false, maxOutput: 8192 },
    isDefault: false,
  },
];

/** 绑定在非默认模型上的会话（settings JSON 健康——providerId 为有效绑定值）。 */
const BASE_SESSION = {
  id: 's-1',
  title: '测试会话',
  teamId: 't-1',
  modelId: 'm-other',
  settings: {
    modelId: 'm-other',
    providerId: 'p-2',
    taskType: null,
    thinkingLevel: 'medium',
    approvalPolicy: 'ask_when_needed',
    sandboxMode: null,
  },
  effectiveThinkingLevel: 'medium',
  effectiveApprovalPolicy: 'ask_when_needed',
};

/** PATCH 行为模拟路由真语义的 client：settings.providerId 空值（""/null/缺位同
 *  EMPTY_SETTINGS 兜底形态）→ 抛「资源不存在」（防探测门 ""→nil UUID 404 同款）；
 *  有效值接受并模拟 modelId 桥投影（字符串→列）+ settings 落库 → reload 后可见。 */
function makeClient(opts?: { models?: unknown; settings?: unknown }) {
  const session: Record<string, unknown> = {
    ...BASE_SESSION,
    settings: opts?.settings !== undefined ? opts.settings : { ...BASE_SESSION.settings },
  };
  const patchCalls: unknown[] = [];
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { method?: string; json?: unknown }) => {
      if (path.endsWith('/api/sessions/s-1') && init?.method === 'PATCH') {
        patchCalls.push(init.json);
        const settings = (init.json as { settings: Record<string, unknown> }).settings;
        // 供应商防探测门（routes/sessions.rs 同款）：空串/缺位 → 404
        const pid = settings.providerId;
        if (typeof pid !== 'string' || pid.length === 0) {
          throw new Error('资源不存在');
        }
        // modelId 桥（字符串才投影列——与路由桥一致）
        if (typeof settings.modelId === 'string') session.modelId = settings.modelId;
        session.settings = settings;
        // 生效值回显（服务端 merge 后 effective* 跟随——reload 回显数据源）
        if (typeof settings.approvalPolicy === 'string') {
          session.effectiveApprovalPolicy = settings.approvalPolicy;
        }
        return null;
      }
      if (path.endsWith('/api/sessions/s-1')) return session;
      if (path.includes('/events')) return { items: [], nextCursor: null };
      if (path.includes('/api/teams/') && path.endsWith('/models')) {
        return opts?.models ?? MODELS;
      }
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

/** 点开模型快切菜单并点「默认模型」占位项。 */
async function clickDefaultItem() {
  await userEvent.click(await screen.findByTestId('composer-model-menu-trigger'));
  await userEvent.click(screen.getByTestId('composer-model-menu-item-default'));
}

describe('ChatPage 模型快切「默认模型」回退（item 218 F1）', () => {
  afterEach(() => {
    resetFeedback();
  });

  it('点「默认模型」→ PATCH 显式绑默认锚：modelId/providerId 两键有效值零 null 毒化，toast + reload 回显锚模型', async () => {
    const { client, patchCalls } = makeClient();
    renderChat(client);
    const trigger = await screen.findByTestId('composer-model-menu-trigger');
    // 触发器先于 teamModels 装载渲染（label 暂 null=「默认模型」占位）——等模型
    // 清单到达后的绑定模型回显，再点占位项
    await waitFor(() => expect(trigger).toHaveTextContent('其他模型'));
    await clickDefaultItem();
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    const body = patchCalls[0] as { settings: Record<string, unknown> };
    // 默认锚显式绑定（isDefault 模型与其 provider 成对）
    expect(body.settings.modelId).toBe('m-def');
    expect(body.settings.providerId).toBe('p-1');
    // 无毒化 null：两键均为非空字符串（空串/null 即后端防探测门 404 或 deser 炸）
    expect(typeof body.settings.providerId).toBe('string');
    expect((body.settings.providerId as string).length).toBeGreaterThan(0);
    // 全字段替换：现字段随行（thinkingLevel/approvalPolicy 不丢）
    expect(body.settings.thinkingLevel).toBe('medium');
    expect(body.settings.approvalPolicy).toBe('ask_when_needed');
    // 成功 toast + reload 后触发器回显锚模型 displayName（列已投影）
    await waitFor(() => expect(screen.getByText('已切换为默认模型')).toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByTestId('composer-model-menu-trigger')).toHaveTextContent('默认锚模型'),
    );
  });

  it('回退后控件 PATCH 仍 200（毒化链回归锁）：接着点审批快切「替我批准」→ 第二笔 PATCH 携带有效 providerId + 成功 toast', async () => {
    const { client, patchCalls } = makeClient();
    renderChat(client);
    await clickDefaultItem();
    await waitFor(() => expect(screen.getByText('已切换为默认模型')).toBeInTheDocument());
    // 回退已落库（mock 已接受第一笔）——再触发任一控件修改（审批快切可写档）
    await userEvent.click(await screen.findByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-auto_approve'));
    await waitFor(() => expect(patchCalls).toHaveLength(2));
    const second = patchCalls[1] as { settings: Record<string, unknown> };
    // 毒化属性断言：settings.providerId 为有效绑定值（""/null 会被防探测门 404）
    expect(second.settings.providerId).toBe('p-1');
    // 200 成功路径：mock 未抛「资源不存在」（走到即接受）+ 成功 toast + 回显新档
    await waitFor(() => expect(screen.getByText('会话设置已更新')).toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('替我批准'),
    );
  });

  it('无默认锚团队：点「默认模型」安全跳过——零 PATCH + warning 指路 toast（不毒化不空转）', async () => {
    const { client, patchCalls } = makeClient({
      models: [{ ...MODELS[1] }], // 全员 isDefault=false
    });
    renderChat(client);
    await clickDefaultItem();
    // 安全跳过：不发包（settings JSON 零接触）
    await waitFor(() =>
      expect(
        screen.getByText('团队未设置默认模型——请在供应商管理设置默认模型，或直接选择模型'),
      ).toBeInTheDocument(),
    );
    expect(patchCalls).toHaveLength(0);
  });

  it('毒化存量自愈：GET settings=null（F1 毒化后 dto 形态）点「默认模型」→ PATCH 以有效值覆盖毒化键', async () => {
    const { client, patchCalls } = makeClient({ settings: null });
    renderChat(client);
    await clickDefaultItem();
    await waitFor(() => expect(patchCalls).toHaveLength(1));
    const body = patchCalls[0] as { settings: Record<string, unknown> };
    // 毒化键被有效值覆盖（merge 后 JSON 恢复可反序列化——自愈路径）
    expect(body.settings.modelId).toBe('m-def');
    expect(body.settings.providerId).toBe('p-1');
    await waitFor(() => expect(screen.getByText('已切换为默认模型')).toBeInTheDocument());
  });
});
