import { render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App as AntdApp, ConfigProvider } from 'antd';
import { AppRouter, RequireAuth } from '@/router';
import { ApiClient } from '@/api/client';
import { ApiClientProvider } from '@/api/context';
import { tokenStore } from '@/auth/tokenStore';
import { FeedbackBinder } from '@/feedback';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

describe('RequireAuth 路由守卫', () => {
  it('未登录访问受保护路由重定向 /login', () => {
    tokenStore.clear();
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('登录页')).toBeInTheDocument();
    expect(screen.queryByText('列表页')).not.toBeInTheDocument();
  });

  it('已登录时渲染 Outlet', () => {
    tokenStore.save('a', 'r');
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('列表页')).toBeInTheDocument();
  });
});

// ---- item 45 FE-5：团队域聚合读面路由平路径化 + 旧路径 redirect 保深链 ----

function envelope(data: unknown): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** 页面级权限夹具：覆盖本次平路径化涉及的四域入口守卫（并集判码）。 */
function routeMe() {
  return makeMeFixture({
    teamPerms: ['provider:read', 'menu:projects', 'menu:team_members', 'skill:read', 'skill:manage'],
  });
}

function LocationProbe() {
  const loc = useLocation();
  return <div data-testid="loc">{`${loc.pathname}${loc.search}`}</div>;
}

/** 渲染完整 AppRouter（内存路由）：记录 fetch URL 供深链数据面断言。 */
function renderAppAt(path: string): { calls: string[] } {
  const calls: string[] = [];
  const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    calls.push(url);
    const pathname = new URL(url, 'http://localhost').pathname;
    // 成员/角色列表与团队域插件接口返回裸数组；聚合接口返回 {items} 页信封
    if (
      pathname.endsWith('/members') ||
      pathname.endsWith('/roles') ||
      pathname.includes('/plugins')
    ) {
      return envelope([]);
    }
    return envelope({ items: [], nextCursor: null });
  });
  const client = new ApiClient({
    baseURL: '',
    fetchImpl: fetchImpl as unknown as typeof fetch,
  });
  render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={[path]}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <LocationProbe />
            <AppRouter />
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
  return { calls };
}

async function expectLocation(to: string): Promise<void> {
  await waitFor(() => expect(screen.getByTestId('loc').textContent).toBe(to));
}

describe('FE-5 平路径路由（/providers /projects /capabilities /members）', () => {
  beforeEach(() => {
    resetMe();
  });
  afterEach(() => {
    tokenStore.clear();
  });

  it('平路径直达：/providers → 模型供应商页', async () => {
    await setupMe(routeMe());
    renderAppAt('/providers');
    expect(await screen.findByRole('heading', { name: '模型供应商' })).toBeInTheDocument();
    await expectLocation('/providers');
  });

  it('平路径直达：/projects → 项目管理页', async () => {
    await setupMe(routeMe());
    renderAppAt('/projects');
    expect(await screen.findByRole('heading', { name: '项目管理' })).toBeInTheDocument();
    await expectLocation('/projects');
  });

  it('平路径直达：/capabilities → 能力管理三 tab（Skill 首 tab）', async () => {
    await setupMe(routeMe());
    renderAppAt('/capabilities');
    expect(await screen.findByRole('tab', { name: 'Skill' })).toBeInTheDocument();
    expect(screen.getByText('Skill 管理')).toBeVisible();
    await expectLocation('/capabilities');
  });

  it('平路径直达：/members 缺省回落首个团队（tm-1）数据面', async () => {
    await setupMe(routeMe());
    const { calls } = renderAppAt('/members');
    expect(await screen.findByRole('heading', { name: '团队成员' })).toBeInTheDocument();
    await waitFor(() => expect(calls.some((u) => u.includes('/api/teams/tm-1/members'))).toBe(true));
    await expectLocation('/members');
  });
});

describe('附件库路由（item 316 G7 F-1：/attachments 复用 menu:sessions 门）', () => {
  beforeEach(() => {
    resetMe();
  });
  afterEach(() => {
    tokenStore.clear();
  });

  it('平路径直达：/attachments → 附件库页', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    renderAppAt('/attachments');
    expect(await screen.findByRole('heading', { name: '附件库' })).toBeInTheDocument();
    await expectLocation('/attachments');
  });

  it('无 menu:sessions → ForbiddenPage（路由级守卫 403）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read'] }));
    renderAppAt('/attachments');
    expect(await screen.findByTestId('forbidden-page')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: '附件库' })).not.toBeInTheDocument();
  });
});

describe('FE-5 旧路径 redirect 保深链（/teams/:teamId/* → 平路径）', () => {
  beforeEach(() => {
    resetMe();
  });
  afterEach(() => {
    tokenStore.clear();
  });

  it.each([
    ['/teams/tm-1/providers', '/providers'],
    ['/teams/tm-1/projects', '/projects'],
    ['/teams/tm-1/capabilities', '/capabilities'],
    ['/teams/tm-1/capabilities?tab=mcp', '/capabilities?tab=mcp'],
    ['/teams/tm-1/skills', '/capabilities'],
    ['/teams/tm-1/mcp-servers', '/capabilities?tab=mcp'],
    ['/teams/tm-1/plugins', '/capabilities?tab=plugins'],
    ['/teams/tm-1/members', '/members?teamId=tm-1'],
  ])('旧路径 %s → %s', async (from, to) => {
    await setupMe(routeMe());
    renderAppAt(from);
    await expectLocation(to);
  });

  it('旧成员深链 /teams/tm-1/members 保活：redirect 后按 ?teamId=tm-1 拉该团队成员', async () => {
    await setupMe(routeMe());
    const { calls } = renderAppAt('/teams/tm-1/members');
    await expectLocation('/members?teamId=tm-1');
    await waitFor(() => expect(calls.some((u) => u.includes('/api/teams/tm-1/members'))).toBe(true));
  });

  it('旧能力深链 /teams/tm-1/capabilities?tab=plugins 保活：redirect 后落插件 tab', async () => {
    await setupMe(routeMe());
    renderAppAt('/teams/tm-1/capabilities?tab=plugins');
    await expectLocation('/capabilities?tab=plugins');
    expect(await screen.findByRole('tab', { name: '插件', selected: true })).toBeInTheDocument();
  });
});
