// AppSidebar 测试（会话区退役精简版 + 新建钮移除）：导航分组渲染 / 会话区退役断言 /
// 新建会话钮不存在（owner 终验裁定移除）/「会话」菜单入口（含平台管理员形状）/
// 页脚账户与主题切换。历史会话分组/行操作/创建弹窗例随会话区退役移除——会话列表
// 语义归 SessionsPage（其测试在 SessionsPage.test.tsx）。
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
              <Route path="/attachments" element={<div>附件库页</div>} />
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
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'menu:sessions', 'skill:manage'] }));
    renderSidebar();
    expect(screen.queryByTestId('sidebar-sessions')).not.toBeInTheDocument();
    expect(screen.queryByText('会话列表')).not.toBeInTheDocument();
    expect(screen.queryByText('加载更多')).not.toBeInTheDocument();
    // 新建会话钮整颗移除（owner 终验裁定原设计作废），创建入口归会话页弹窗
    expect(screen.queryByRole('button', { name: '新建会话' })).not.toBeInTheDocument();
    expect(document.querySelector('button.sb-new')).toBeNull();
  });

  it('「会话」菜单入口：持 menu:sessions 团队可见，点击跳 /sessions 列表页', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'menu:sessions', 'skill:manage'] }));
    renderSidebar(['/sessions/abc']);
    const entry = screen.getByText('会话');
    expect(entry.closest('a')).toHaveAttribute('href', '/sessions');
    await userEvent.click(entry);
    expect(screen.getByText('会话管理页')).toBeInTheDocument();
  });

  it('「附件库」菜单入口：持 menu:sessions 团队可见，点击跳 /attachments 库页（item 316 G7 F-1）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    renderSidebar(['/attachments']);
    const entry = screen.getByText('附件库');
    expect(entry.closest('a')).toHaveAttribute('href', '/attachments');
    expect(entry.closest('a')).toHaveClass('active');
    await userEvent.click(entry);
    expect(screen.getByText('附件库页')).toBeInTheDocument();
  });

  it('「附件库」入口无 menu:sessions 不可见', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read'] }));
    renderSidebar();
    expect(screen.queryByText('附件库')).not.toBeInTheDocument();
  });

  it('「会话」菜单入口：平台管理员（团队码源为空）可见（终验缺陷修复——聚合面入口不依赖团队上下文）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true, teamPerms: [] }));
    renderSidebar();
    expect(screen.getByText('会话').closest('a')).toHaveAttribute('href', '/sessions');
    // 既有分组不受影响：组织管理/资源管理两组头在
    expect(screen.getAllByText('组织管理').length).toBeGreaterThan(0);
    expect(screen.getAllByText('资源管理').length).toBeGreaterThan(0);
  });

  it('菜单分组渲染：组织管理/资源管理组头在（menu 码过滤）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'skill:manage'] }));
    renderSidebar();
    expect(screen.getAllByText('组织管理').length).toBeGreaterThan(0);
    expect(screen.getAllByText('资源管理').length).toBeGreaterThan(0);
  });

  it('能力管理三合一（cortex 形态借面）：单入口在，Skill/MCP/插件三入口不再单列', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'menu:sessions', 'skill:manage'] }));
    renderSidebar();
    const entry = screen.getByText('能力管理');
    expect(entry.closest('a')).toHaveAttribute('href', '/capabilities');
    expect(screen.queryByText('Skill 管理')).not.toBeInTheDocument();
    expect(screen.queryByText('MCP 管理')).not.toBeInTheDocument();
    expect(screen.queryByText('插件管理')).not.toBeInTheDocument();
  });

  it('FE-5 平路径菜单链接：模型供应商/项目管理/团队成员/能力管理均无 teamId 占位', async () => {
    await setupMe(
      makeMeFixture({
        teamPerms: ['provider:read', 'menu:projects', 'menu:team_members', 'skill:read'],
      }),
    );
    renderSidebar();
    expect(screen.getByText('模型供应商').closest('a')).toHaveAttribute('href', '/providers');
    expect(screen.getByText('项目管理').closest('a')).toHaveAttribute('href', '/projects');
    expect(screen.getByText('团队成员').closest('a')).toHaveAttribute('href', '/members');
    expect(screen.getByText('能力管理').closest('a')).toHaveAttribute('href', '/capabilities');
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
});
