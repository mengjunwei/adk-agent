// 会话设置页测试（批4b v8 升级）：供应商必选绑定 + 模型级联（optgroup 分组）+ 保存 PATCH。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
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
            approvalPolicy: 'if_needed',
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
        <Routes>
          <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('SessionSettingsPage', () => {
  it('加载会话现值与模型列表（供应商必选绑定 + 级联）', async () => {
    const { client } = makeClient();
    renderSettings(client);
    try {
      await waitFor(() => expect(screen.getByLabelText('模型')).toHaveValue('m-2'), { timeout: 3000 });
    } catch {
      screen.debug(undefined, 5000);
      throw new Error('DBG-SETTINGS');
    }
    expect(screen.getByLabelText('供应商（必选）')).toHaveValue('pv-1');
    expect(screen.getByLabelText('思考级别')).toHaveValue('high');
    expect(screen.getByLabelText('审批策略')).toHaveValue('if_needed');
    expect(screen.getByRole('option', { name: '模型二号' })).toBeInTheDocument();
  });

  it('修改后保存发出 PATCH 请求（settings 含 providerId/taskType）', async () => {
    const { client, calls } = makeClient();
    renderSettings(client);
    try {
      await waitFor(() => expect(screen.getByLabelText('模型')).toHaveValue('m-2'), { timeout: 3000 });
    } catch {
      screen.debug(undefined, 5000);
      throw new Error('DBG-SETTINGS');
    }
    await userEvent.selectOptions(screen.getByLabelText('思考级别'), 'low');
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
    try {
      await waitFor(() => expect(screen.getByLabelText('模型')).toHaveValue('m-2'), { timeout: 3000 });
    } catch {
      screen.debug(undefined, 5000);
      throw new Error('DBG-SETTINGS');
    }
    await userEvent.selectOptions(screen.getByLabelText('任务类型'), 'vision');
    // 选择即写入 settings（保存时随 PATCH 上行——路由判定在运行侧）
    await userEvent.click(screen.getByRole('button', { name: '保存设置' }));
    await waitFor(() => expect(screen.getByText('已保存')).toBeInTheDocument());
    const patch = calls.find((c) => c.method === 'PATCH');
    expect(patch?.json).toMatchObject({ settings: { taskType: 'vision' } });
  });
});
