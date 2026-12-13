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
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown; method?: string }) => {
      calls.push({ path, json: init?.json, method: init?.method });
      if (path === '/api/sessions/s-1') {
        return {
          id: 's-1',
          teamId: 't-1',
          title: '测试会话',
          settings: { modelId: 'm-2', thinkingLevel: 'high', approvalPolicy: 'if_needed' },
        };
      }
      if (path === '/api/teams/t-1/models') {
        return {
          items: [
            { id: 'm-1', displayName: '模型一号' },
            { id: 'm-2', displayName: '模型二号' },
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
  it('加载会话现值与模型列表', async () => {
    const { client } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(screen.getByLabelText('模型')).toHaveValue('m-2'));
    expect(screen.getByLabelText('思考级别')).toHaveValue('high');
    expect(screen.getByLabelText('审批策略')).toHaveValue('if_needed');
    expect(screen.getByRole('option', { name: '模型一号' })).toBeInTheDocument();
  });

  it('修改后保存发出 PATCH 请求', async () => {
    const { client, calls } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(screen.getByLabelText('思考级别')).toHaveValue('high'));
    await userEvent.selectOptions(screen.getByLabelText('思考级别'), 'low');
    await userEvent.click(screen.getByRole('button', { name: '保存设置' }));
    await waitFor(() => expect(screen.getByText('已保存')).toBeInTheDocument());
    const patch = calls.find((c) => c.path === '/api/sessions/s-1' && c.method === 'PATCH');
    expect(patch?.json).toMatchObject({ settings: { thinkingLevel: 'low', modelId: 'm-2' } });
  });
});
