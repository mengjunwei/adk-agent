// 会话设置页测试（批4b v8 →批5-1 antd 断言面重写）：
// 供应商必选绑定 + 模型级联 + 保存 PATCH 三组行为语义全保留（PM 裁定），
// DOM 断言按 antd Select 交互重写（combobox 显示文本 / mouseDown 开下拉点选项）。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { App as AntdApp, ConfigProvider } from 'antd';
import { describe, expect, it, vi } from 'vitest';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

function makeClient() {
  const calls: Array<{ path: string; json: unknown; method?: string }> = [];
  const client = {
    listProviders: vi.fn().mockResolvedValue([
      { id: 'pv-1', name: '本地 cc 代理', protocol: 1, baseUrl: '', keySuffix: '', enabled: true },
    ]),
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown; method?: string }) => {
      calls.push({ path, json: init?.json, method: init?.method });
      if (path === '/api/sessions/s-1') {
        return {
          id: 's-1',
          teamId: 't-1',
          title: '测试会话',
          settings: {
            modelId: 'm-2',
            providerId: 'pv-1',
            taskType: null,
            thinkingLevel: 'high',
            approvalPolicy: 'ask_when_needed',
          },
        };
      }
      if (path === '/api/teams/t-1/providers') {
        return [{ id: 'pv-1', name: '本地 cc 代理', protocol: 1, baseUrl: '', keySuffix: '', enabled: true }];
      }
      if (path === '/api/teams/t-1/models') {
        return {
          items: [
            {
              id: 'm-1',
              providerId: 'pv-1',
              modelKey: 'm-1-key',
              displayName: '模型一号',
              capabilities: { contextWindow: 128000n, thinking: false, vision: false, maxOutput: 8192n, tags: [] },
              isDefault: false,
            },
            {
              id: 'm-2',
              providerId: 'pv-1',
              modelKey: 'm-2-key',
              displayName: '模型二号',
              capabilities: { contextWindow: 128000n, thinking: true, vision: false, maxOutput: 8192n, tags: [] },
              isDefault: false,
            },
          ],
          nextCursor: null,
        };
      }
      return null;
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

function renderSettings(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1/settings']}>
        {/* antd 上下文（与生产 ThemedProviders 同口径：App 供 message 桥） */}
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <Routes>
              <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

/** antd Select 显示文本（combobox selection item 所在 .ant-select 容器）。 */
function selectionOf(label: string | RegExp): HTMLElement | null {
  return screen.getByLabelText(label).closest('.ant-select');
}

/** 开下拉 → 点选项（等价原 selectOptions 语义；jsdom 经 mouseDown 开 rc-select）。 */
async function pickOption(label: string | RegExp, optionText: string): Promise<void> {
  fireEvent.mouseDown(screen.getByLabelText(label).closest('.ant-select-selector')!);
  // 选项文本在 content 子节点（item 本体无直接文本——RTL getNodeText 只认直接文本）
  const option = await screen.findByText(optionText, { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
  await userEvent.click(option);
}

describe('SessionSettingsPage（批5-1 antd 断言面）', () => {
  it('加载会话现值与模型列表（供应商必选绑定 + 级联）', async () => {
    const { client } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(selectionOf(/^模型/)).toHaveTextContent('模型二号'), { timeout: 3000 });
    expect(selectionOf(/^供应商/)).toHaveTextContent('本地 cc 代理');
    expect(selectionOf('思考级别')).toHaveTextContent('高');
    expect(selectionOf('审批策略')).toHaveTextContent('按需确认');
  });

  it('修改后保存发出 PATCH 请求（settings 含 providerId/taskType）', async () => {
    const { client, calls } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(selectionOf(/^模型/)).toHaveTextContent('模型二号'), { timeout: 3000 });
    await pickOption('思考级别', '低');
    expect(selectionOf('思考级别')).toHaveTextContent('低');
    await userEvent.click(screen.getByRole('button', { name: '保存设置' }));
    await waitFor(() => expect(screen.getByText('已保存')).toBeInTheDocument());
    const patch = calls.find((c) => c.method === 'PATCH');
    expect(patch?.path).toBe('/api/sessions/s-1');
    expect(patch?.json).toMatchObject({
      settings: { thinkingLevel: 'low', modelId: 'm-2', providerId: 'pv-1' },
    });
  });

  it('任务类型选择（批4a 能力路由信号，受控五值）', async () => {
    const { client, calls } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(selectionOf(/^模型/)).toHaveTextContent('模型二号'), { timeout: 3000 });
    // 选择即写入 settings（保存时随 PATCH 上行——路由判定在运行侧）
    await pickOption(/^任务类型/, '视觉任务');
    await userEvent.click(screen.getByRole('button', { name: '保存设置' }));
    await waitFor(() => expect(screen.getByText('已保存')).toBeInTheDocument());
    const patch = calls.find((c) => c.method === 'PATCH');
    expect(patch?.json).toMatchObject({ settings: { taskType: 'vision' } });
  });
});
