import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppShell } from '@/components/AppShell';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

function pageOf(items: unknown[], nextCursor: string | null): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data: { items, nextCursor } }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

function renderShell(initialEntries: string[]) {
  const client = new ApiClient({ baseURL: '', fetchImpl: vi.fn().mockResolvedValue(pageOf([], null)) });
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={initialEntries}>
        <Routes>
          <Route element={<AppShell />}>
            <Route path="/" element={<div>主页内容</div>} />
            <Route path="/sessions/:id" element={<div>聊天内容</div>} />
            <Route path="/account" element={<div>账户内容</div>} />
          </Route>
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  localStorage.removeItem('adk.sidebarCollapsed');
});

describe('AppShell（应用壳：常驻侧栏 + 主区）', () => {
  it('默认渲染侧栏 + 主区（Outlet 内容）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'menu:sessions', 'skill:manage'] }));
    renderShell(['/']);
    expect(screen.getByTestId('app-sidebar')).toBeInTheDocument();
    expect(screen.getByText('主页内容')).toBeInTheDocument();
    // 侧栏结构：品牌头 / 菜单分组（含「会话」入口）/ 页脚主题钮
    expect(screen.getByText('adk-agent')).toBeInTheDocument();
    // 新建会话钮整颗移除（owner 终验裁定）：钮不存在，「会话」菜单入口仍在
    expect(screen.queryByRole('button', { name: '新建会话' })).not.toBeInTheDocument();
    expect(screen.getByText('会话').closest('a')).toHaveAttribute('href', '/sessions');
    // 会话区退役（导航重设计形态①）：侧栏回归纯导航，会话列表语义归 /sessions 页
    expect(screen.queryByTestId('sidebar-sessions')).not.toBeInTheDocument();
    expect(screen.getByTestId('app-sidebar')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '切换主题' })).toBeInTheDocument();
  });

  it('收起钮切换折叠态并写入 localStorage', async () => {
    renderShell(['/']);
    await userEvent.click(screen.getByRole('button', { name: '收起侧栏' }));
    expect(screen.getByTestId('app-sidebar').className).toContain('collapsed');
    expect(localStorage.getItem('adk.sidebarCollapsed')).toBe('1');
    await userEvent.click(screen.getByRole('button', { name: '展开侧栏' }));
    expect(screen.getByTestId('app-sidebar').className).not.toContain('collapsed');
    expect(localStorage.getItem('adk.sidebarCollapsed')).toBe('0');
  });

  it('折叠状态从 localStorage 记忆恢复', () => {
    localStorage.setItem('adk.sidebarCollapsed', '1');
    renderShell(['/']);
    expect(screen.getByTestId('app-sidebar').className).toContain('collapsed');
  });

  it('窄屏抽屉：汉堡钮开抽屉、点遮罩收起', async () => {
    renderShell(['/']);
    // 遮罩未开时不存在
    expect(screen.queryByTestId('sidebar-mask')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: '打开侧栏' }));
    expect(screen.getByTestId('app-sidebar').className).toContain('drawer-open');
    expect(screen.getByTestId('sidebar-mask')).toBeInTheDocument();
    await userEvent.click(screen.getByTestId('sidebar-mask'));
    expect(screen.queryByTestId('sidebar-mask')).toBeNull();
    expect(screen.getByTestId('app-sidebar').className).not.toContain('drawer-open');
  });

  it('/#/sessions/:id 直达渲染聊天页（路由兼容）', () => {
    renderShell(['/sessions/abc-1']);
    expect(screen.getByText('聊天内容')).toBeInTheDocument();
    expect(screen.getByTestId('app-sidebar')).toBeInTheDocument();
  });
});
