// 路由级守卫 RequirePermRoute：码源已下发但无码 → ForbiddenPage；码源未下发 fail-open 放行。
import { render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiClientProvider } from '@/api/context';
import { RequirePermRoute } from '@/auth/RequirePermRoute';
import { clearMe, fetchMe } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

const ME_WITH_PERM = {
  user: { id: 'u-1', username: 'admin', displayName: '管理员' },
  isPlatformAdmin: false,
  tenants: [
    { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: ['menu:teams'] },
  ],
  teams: [],
};

async function setupMe(payload: unknown): Promise<void> {
  tokenStore.save('a', 'r');
  const client = { getMe: async () => payload } as unknown as ApiClient;
  await fetchMe(client);
}

function renderRoute(code: string, scope: 'platform' | 'tenant' | 'team'): void {
  const client = { httpFetch: vi.fn() } as unknown as ApiClient;
  render(
    <MemoryRouter>
      <ApiClientProvider client={client}>
        <RequirePermRoute code={code} scope={scope}>
          <div>受限页面</div>
        </RequirePermRoute>
      </ApiClientProvider>
    </MemoryRouter>,
  );
}

beforeEach(() => {
  localStorage.clear();
  clearMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('RequirePermRoute（路由级守卫）', () => {
  it('码源已下发但无码 → 渲染 ForbiddenPage（403 页，非空白）', async () => {
    await setupMe(ME_WITH_PERM);
    renderRoute('menu:roles', 'tenant');
    expect(screen.getByTestId('forbidden-page')).toBeInTheDocument();
    expect(screen.getByText('无权限访问')).toBeInTheDocument();
    expect(screen.getByText('返回首页')).toBeInTheDocument();
    expect(screen.queryByText('受限页面')).not.toBeInTheDocument();
  });

  it('持码 → children 正常渲染', async () => {
    await setupMe(ME_WITH_PERM);
    renderRoute('menu:teams', 'tenant');
    expect(screen.getByText('受限页面')).toBeInTheDocument();
    expect(screen.queryByTestId('forbidden-page')).not.toBeInTheDocument();
  });

  it('码源未下发（phase3 降级）→ fail-open 放行 children，不落 403 页', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    renderRoute('menu:roles', 'tenant');
    expect(screen.getByText('受限页面')).toBeInTheDocument();
    expect(screen.queryByTestId('forbidden-page')).not.toBeInTheDocument();
  });

  it('平台码：非平台管理员 → ForbiddenPage', async () => {
    await setupMe(ME_WITH_PERM);
    renderRoute('tenant:manage', 'platform');
    expect(screen.getByTestId('forbidden-page')).toBeInTheDocument();
  });

  it('me 装载中（loading 且无 me）→ 不判定，不误落 403 页闪现', async () => {
    tokenStore.save('a', 'r');
    // 永不 resolve 的 getMe：fetchMe 停在 loading 态
    const client = { getMe: () => new Promise(() => {}) } as unknown as ApiClient;
    void fetchMe(client);
    renderRoute('menu:roles', 'tenant');
    expect(screen.queryByTestId('forbidden-page')).not.toBeInTheDocument();
    expect(screen.queryByText('受限页面')).not.toBeInTheDocument();
  });
});

describe('RequirePermRoute permAny（item 45 FE-3：团队域路由并集守卫）', () => {
  function renderPermAny(codes: string[]): void {
    const client = { httpFetch: vi.fn() } as unknown as ApiClient;
    render(
      <MemoryRouter>
        <ApiClientProvider client={client}>
          <RequirePermRoute permAny={codes}>
            <div>受限页面</div>
          </RequirePermRoute>
        </ApiClientProvider>
      </MemoryRouter>,
    );
  }

  /** 双团队夹具：首团队缺码、次团队持码（误杀修复锚形状）。 */
  const TWO_TEAMS_SPLIT = {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
    ],
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: [],
      },
      {
        id: 'tm-2',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队二',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: ['menu:team_members'],
      },
    ],
  };

  it('首团队缺码、次团队持码 → children 正常渲染（团队路由不系 currentTeam）', async () => {
    await setupMe(TWO_TEAMS_SPLIT);
    renderPermAny(['menu:team_members']);
    expect(screen.getByText('受限页面')).toBeInTheDocument();
    expect(screen.queryByTestId('forbidden-page')).not.toBeInTheDocument();
  });

  it('码源已下发但两团队皆缺码 → ForbiddenPage（fail-closed 负例）', async () => {
    await setupMe({
      ...TWO_TEAMS_SPLIT,
      teams: TWO_TEAMS_SPLIT.teams.map((t) => ({ ...t, perms: ['session:create'] })),
    });
    renderPermAny(['menu:team_members']);
    expect(screen.getByTestId('forbidden-page')).toBeInTheDocument();
    expect(screen.queryByText('受限页面')).not.toBeInTheDocument();
  });

  it('码源未下发（phase3 降级）→ fail-open 放行 children，不落 403 页', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    renderPermAny(['menu:team_members']);
    expect(screen.getByText('受限页面')).toBeInTheDocument();
    expect(screen.queryByTestId('forbidden-page')).not.toBeInTheDocument();
  });
});
