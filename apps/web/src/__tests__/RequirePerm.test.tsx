// RequirePerm 权限守卫渲染测试（A1 Task 5.1；ContextSwitcher 段随组件退役摘除——GLOBALVIEW 一期收口）。
import { render } from '@testing-library/react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiClientProvider } from '@/api/context';
import { RequirePerm } from '@/auth/RequirePerm';
import { clearMe, fetchMe } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

function meFixture() {
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: ['menu:teams'] },
    ],
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: ['menu:team_members'],
      },
    ],
  };
}

async function setupMe(getMePayload: unknown): Promise<void> {
  tokenStore.save('a', 'r');
  const client = { getMe: vi.fn().mockResolvedValue(getMePayload) } as unknown as ApiClient;
  await fetchMe(client);
}

function withProvider(ui: React.ReactElement): React.ReactElement {
  const client = { httpFetch: vi.fn() } as unknown as ApiClient;
  return <ApiClientProvider client={client}>{ui}</ApiClientProvider>;
}

beforeEach(() => {
  localStorage.clear();
  clearMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('RequirePerm', () => {
  it('持码渲染 children，无码渲染 null（区块门控）', async () => {
    await setupMe(meFixture());
    const { container: granted } = render(
      withProvider(
        <RequirePerm code="menu:teams" scope="tenant">
          <div>受控内容</div>
        </RequirePerm>,
      ),
    );
    expect(granted.textContent).toContain('受控内容');
    const { container: denied } = render(
      withProvider(
        <RequirePerm code="menu:roles" scope="tenant">
          <div>受控内容</div>
        </RequirePerm>,
      ),
    );
    expect(denied.textContent).toBe('');
  });

  it('平台码无隐式旁路：非平台管理员即使持租户/团队码也不可见平台区块', async () => {
    await setupMe(meFixture());
    const { container } = render(
      withProvider(
        <RequirePerm code="tenant:manage" scope="platform">
          <div>平台区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toBe('');
  });

  it('码源未下发（phase3 降级）→ fail-open：租户/团队区块照常渲染（后端 403 兜底）', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    for (const scope of ['tenant', 'team'] as const) {
      const { container } = render(
        withProvider(
          <RequirePerm code="menu:anything" scope={scope}>
            <div>降级区块</div>
          </RequirePerm>,
        ),
      );
      expect(container.textContent).toContain('降级区块');
    }
  });
});

describe('RequirePerm permAny（item 45 FE-3：团队域并集守卫）', () => {
  /** 双团队夹具：首团队/次团队权限集可分离（误杀修复锚的核心形状）。 */
  function twoTeamFixture(first: string[], second: string[]) {
    return {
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
          perms: [...first],
        },
        {
          id: 'tm-2',
          tenantId: 't-1',
          tenantName: '租户一',
          name: '团队二',
          roleCode: 'team_admin',
          roleName: '团队管理员',
          perms: [...second],
        },
      ],
    };
  }

  it('首团队缺码、次团队持码 → 区块渲染（不系 currentTeam；页头写钮并集口径）', async () => {
    await setupMe(twoTeamFixture([], ['provider:manage']));
    const { container } = render(
      withProvider(
        <RequirePerm permAny={['provider:manage']}>
          <div>并集区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toContain('并集区块');
  });

  it('两团队皆缺码 → null（fail-closed）', async () => {
    await setupMe(twoTeamFixture(['session:create'], ['session:create']));
    const { container } = render(
      withProvider(
        <RequirePerm permAny={['provider:manage']}>
          <div>并集区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toBe('');
  });

  it('码组全空 → null（运行时防御，与 can() 空串同款恒 false）', async () => {
    await setupMe(twoTeamFixture(['provider:manage'], ['provider:manage']));
    const { container } = render(
      withProvider(
        <RequirePerm permAny={[]}>
          <div>并集区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toBe('');
  });

  it('平台管理员（零团队零码源）→ 放行（与 menus 团队域节点同款口径）', async () => {
    await setupMe({
      user: { id: 'u-2', username: 'root', displayName: '平台管理员' },
      isPlatformAdmin: true,
      tenants: [],
      teams: [],
    });
    const { container } = render(
      withProvider(
        <RequirePerm permAny={['provider:manage']}>
          <div>并集区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toContain('并集区块');
  });

  it('码源已下发（有租户）但零团队归属 → null（fail-closed 负例）', async () => {
    await setupMe({
      user: { id: 'u-1', username: 'admin', displayName: '管理员' },
      isPlatformAdmin: false,
      tenants: [
        {
          id: 't-1',
          name: '租户一',
          roleCode: 'tenant_admin',
          roleName: '租户管理员',
          perms: ['menu:teams'],
        },
      ],
      teams: [],
    });
    const { container } = render(
      withProvider(
        <RequirePerm permAny={['provider:manage']}>
          <div>并集区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toBe('');
  });

  it('码源未下发（phase3 降级）→ fail-open 放行（后端 403 兜底）', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    const { container } = render(
      withProvider(
        <RequirePerm permAny={['provider:manage']}>
          <div>降级区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toContain('降级区块');
  });
});
