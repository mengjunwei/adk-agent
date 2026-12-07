import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { SessionListPage } from '@/pages/SessionListPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

function pageOf(items: unknown[], nextCursor: string | null): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data: { items, nextCursor } }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

// 注：vitest 5 的 ReturnType<typeof vi.fn> 宽化为 Mock<Procedure | Constructable>，
// 不可赋给 ApiClient 的 fetchImpl（typeof fetch）——与 LoginPage.test 一致用 typeof fetch。
function renderList(fetchImpl: typeof fetch) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<SessionListPage />} />
          <Route path="/sessions/:id" element={<div>聊天页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('SessionListPage', () => {
  it('渲染列表数据（标题与时间）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      pageOf(
        [
          { id: 's-1', title: '重构认证模块', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', title: '写部署文档', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        null,
      ),
    );
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('重构认证模块')).toBeInTheDocument());
    expect(screen.getByText('写部署文档')).toBeInTheDocument();
    expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?before=&limit=20', expect.anything());
    // 列表行形态：cell-title/cell-muted 排版 + hover 淡蓝底（list-row 语言）
    const row = screen.getByText('重构认证模块').closest('a');
    expect(row?.className).toContain('list-row');
    expect(row?.querySelector('.cell-muted')).not.toBeNull();
  });

  it('空列表显示引导文案', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(pageOf([], null));
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('暂无会话')).toBeInTheDocument());
    // 引导副文案指向新建入口
    expect(screen.getByText('点击「新建会话」开始对话')).toBeInTheDocument();
  });

  it('新建会话 POST 后跳转聊天页', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(pageOf([], null))
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            code: 0,
            message: 'ok',
            data: { id: 's-new', title: '', lastActiveAt: '2026-11-22T08:00:00Z' },
          }),
          { status: 200 },
        ),
      );
    renderList(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('button', { name: '新建会话' })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: '新建会话' }));
    await waitFor(() => expect(screen.getByText('聊天页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith(
      '/api/sessions',
      expect.objectContaining({ json: { source: 1 } }),
    );
  });

  it('点击下一页携带 nextCursor 续拉', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(
        pageOf([{ id: 's-1', title: '第一页', lastActiveAt: '2026-11-22T08:00:00Z' }], '1'),
      )
      .mockResolvedValueOnce(
        pageOf([{ id: 's-2', title: '第二页', lastActiveAt: '2026-11-21T08:00:00Z' }], null),
      );
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('第一页')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '加载更多' }));
    await waitFor(() => expect(screen.getByText('第二页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith(
      '/api/sessions?before=1&limit=20',
      expect.anything(),
    );
  });
});
