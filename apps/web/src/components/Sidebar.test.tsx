// AppSidebar 测试（会话导航重设计形态①——侧栏会话区退役精简版）：导航分组渲染 /
// 会话区退役断言 / 新建会话钮跳会话页 / 页脚账户与主题切换 / 无团队上下文新建禁用。
// 历史会话分组/行操作/创建弹窗例随会话区退役移除——会话列表语义归 SessionsPage
// （其测试在 SessionsPage.test.tsx）。
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Outlet, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { AppSidebar } from '@/components/AppSidebar';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { ConfigProvider } from 'antd';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

function jsonResponse(payload: unknown): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data: payload }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

function makeSidebarFetch(): typeof fetch {
  return vi.fn(async () => jsonResponse({ items: [], next_cursor: null })) as unknown as typeof fetch;
}

function renderSidebar(initialEntries: string[] = ['/']) {
  const client = new ApiClient({ baseURL: '', fetchImpl: makeSidebarFetch() });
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
        <ConfigProvider autoInsertSpaceInButton={false}>
          <Routes>
            <Route element={<TestShell />}>
              <Route path="/" element={<div>主页空态</div>} />
              <Route path="/sessions" element={<div>会话管理页</div>} />
              <Route path="/sessions/:id" element={<div>聊天页</div>} />
              <Route path="/account" element={<div>账户页</div>} />
            </Route>
          </Routes>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('AppSidebar（会话区退役精简版）', () => {
  beforeEach(() => {
    resetMe();
  });

  it('会话区退役：侧栏无会话轨道/分组/加载更多，回归纯导航', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'skill:manage'] }));
    renderSidebar();
    expect(screen.queryByTestId('sidebar-sessions')).not.toBeInTheDocument();
    expect(screen.queryByText('会话列表')).not.toBeInTheDocument();
    expect(screen.queryByText('加载更多')).not.toBeInTheDocument();
    // 新建会话钮保留（跳会话页入口）
    expect(screen.getAllByText('新建会话').length).toBeGreaterThan(0);
  });

  it('新建会话钮：点击跳会话管理页（/sessions）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'skill:manage'] }));
    renderSidebar(['/sessions/abc']);
    await userEvent.click(screen.getAllByText('新建会话')[0]!);
    expect(screen.getByText('会话管理页')).toBeInTheDocument();
  });

  it('菜单分组渲染：组织管理/资源管理组头在（menu 码过滤）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'skill:manage'] }));
    renderSidebar();
    expect(screen.getAllByText('组织管理').length).toBeGreaterThan(0);
    expect(screen.getAllByText('资源管理').length).toBeGreaterThan(0);
  });

  it('页脚账户入口：点击跳账户页（批5-3 清理后唯一账户入口）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create'] }));
    renderSidebar();
    await userEvent.click(screen.getByText('账户与设置'));
    expect(screen.getByText('账户页')).toBeInTheDocument();
  });

  it('主题切换钮：点击翻转 html[data-theme]', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create'] }));
    renderSidebar();
    document.documentElement.removeAttribute('data-theme');
    await userEvent.click(screen.getByRole('button', { name: '切换主题' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
  });

  it('无团队上下文：新建会话钮禁用（tooltip 引导）', async () => {
    resetMe();
    renderSidebar();
    const btn = document.querySelector('button.sb-new') as HTMLButtonElement;
    expect(btn).not.toBeNull();
    expect(btn.disabled).toBe(true);
  });
});
