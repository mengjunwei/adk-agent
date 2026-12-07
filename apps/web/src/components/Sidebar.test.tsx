import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Outlet, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { AppSidebar } from '@/components/AppSidebar';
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
function renderSidebar(fetchImpl: typeof fetch, initialEntries: string[] = ['/']) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  // 测试壳：与真实 AppShell 同构（侧栏 + Outlet），侧栏导航/高亮在真实路由语境下验证
  function TestShell() {
    return (
      <div>
        <AppSidebar
          collapsed={false}
          drawerOpen={false}
          onToggleCollapsed={() => {}}
          onCloseDrawer={() => {}}
        />
        <Outlet />
      </div>
    );
  }
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={initialEntries}>
        <Routes>
          <Route element={<TestShell />}>
            <Route path="/" element={<div>主页空态</div>} />
            <Route path="/sessions/:id" element={<div>聊天页</div>} />
            <Route path="/account" element={<div>账户页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('AppSidebar（应用壳侧栏，承接原会话列表语义）', () => {
  it('渲染会话列表（标题/时间短格式 + 行形态 sb-session）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      pageOf(
        [
          { id: 's-1', title: '重构认证模块', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', title: '写部署文档', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        null,
      ),
    );
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('重构认证模块')).toBeInTheDocument());
    expect(screen.getByText('写部署文档')).toBeInTheDocument();
    expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?before=&limit=20', expect.anything());
    // 行形态：sb-session 语言（dot + 标题 + mono 时间）
    const row = screen.getByText('重构认证模块').closest('a');
    expect(row?.className).toContain('sb-session');
    expect(row?.querySelector('.sb-session-time')).not.toBeNull();
    expect(row?.querySelector('.sb-dot')).not.toBeNull();
  });

  it('空列表显示引导文案', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(pageOf([], null));
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('暂无会话，点击上方新建')).toBeInTheDocument());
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
    renderSidebar(fetchImpl);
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

  it('点击加载更多携带 nextCursor 续拉', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(
        pageOf([{ id: 's-1', title: '第一页', lastActiveAt: '2026-11-22T08:00:00Z' }], '1'),
      )
      .mockResolvedValueOnce(
        pageOf([{ id: 's-2', title: '第二页', lastActiveAt: '2026-11-21T08:00:00Z' }], null),
      );
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('第一页')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '加载更多' }));
    await waitFor(() => expect(screen.getByText('第二页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith(
      '/api/sessions?before=1&limit=20',
      expect.anything(),
    );
  });

  it('当前会话行高亮（/sessions/:id 直达）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      pageOf(
        [
          { id: 's-1', title: '当前会话', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', title: '其他会话', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        null,
      ),
    );
    renderSidebar(fetchImpl, ['/sessions/s-1']);
    await waitFor(() => expect(screen.getByText('当前会话')).toBeInTheDocument());
    const activeRow = screen.getByText('当前会话').closest('a');
    expect(activeRow?.className).toContain('active');
    expect(activeRow?.getAttribute('data-active')).toBe('true');
    const otherRow = screen.getByText('其他会话').closest('a');
    expect(otherRow?.className).not.toContain('active');
  });

  it('点击会话行跳转聊天页', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      pageOf([{ id: 's-9', title: '可跳转会话', lastActiveAt: '2026-11-22T08:00:00Z' }], null),
    );
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('可跳转会话')).toBeInTheDocument());
    await userEvent.click(screen.getByText('可跳转会话'));
    expect(screen.getByText('聊天页')).toBeInTheDocument();
  });

  it('页面导航：账户入口跳账户页', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(pageOf([], null));
    renderSidebar(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('link', { name: '账户' })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('link', { name: '账户' }));
    expect(screen.getByText('账户页')).toBeInTheDocument();
  });

  it('主题切换钮：点击翻转 html[data-theme]', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(pageOf([], null));
    renderSidebar(fetchImpl);
    const themeBtn = await screen.findByRole('button', { name: '切换主题' });
    const before = document.documentElement.dataset.theme;
    await userEvent.click(themeBtn);
    expect(document.documentElement.dataset.theme).not.toBe(before);
    // 持久化写入（useTheme 契约）
    expect(['light', 'dark']).toContain(localStorage.getItem('adk.theme'));
  });
});
