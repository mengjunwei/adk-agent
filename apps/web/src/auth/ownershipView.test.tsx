// 归属判定件单测（item 45 FE-1）：三档判定矩阵（design.md §3.2）+ '—' 约定（§3.3）
// + hook 消费面。纯函数直测矩阵；renderHook 锁 useOwnershipView 装配形态。
import { renderHook } from '@testing-library/react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import { ApiClient, ApiClientProvider } from '@/api/context';
import {
  resolveTeamName,
  resolveTenantNameByTeam,
  resolveTenantNameById,
  useOwnershipView,
} from '@/auth/ownershipView';
import { clearMe, fetchMe, type Me } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

/** me 夹具：租户/团队集与各队 perms 可调（三档矩阵按 teams/tenants 数量驱动）。 */
function makeMe(shape: {
  tenants?: Array<{ id: string; name: string }>;
  teams?: Array<{
    id: string;
    tenantId: string;
    tenantName: string;
    name: string;
    perms?: string[];
  }>;
}): Me {
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: (shape.tenants ?? []).map((t) => ({
      ...t,
      roleCode: 'tenant_admin',
      roleName: '租户管理员',
      perms: [],
    })),
    teams: (shape.teams ?? []).map((t) => ({
      ...t,
      roleCode: 'team_admin',
      roleName: '团队管理员',
      perms: t.perms ?? [],
    })),
  };
}

const ONE_TEAM_ONE_TENANT = makeMe({
  tenants: [{ id: 't-1', name: '租户一' }],
  teams: [{ id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一' }],
});

const TWO_TEAMS_ONE_TENANT = makeMe({
  tenants: [{ id: 't-1', name: '租户一' }],
  teams: [
    { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一' },
    { id: 'tm-2', tenantId: 't-1', tenantName: '租户一', name: '团队二' },
  ],
});

const TWO_TENANTS_TWO_TEAMS = makeMe({
  tenants: [
    { id: 't-1', name: '租户一' },
    { id: 't-2', name: '租户二' },
  ],
  teams: [
    { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一' },
    { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二' },
  ],
});

function clientOf(getMe: unknown): ApiClient {
  return { getMe: vi.fn().mockResolvedValue(getMe) } as unknown as ApiClient;
}

function wrapperOf() {
  const client = { httpFetch: vi.fn() } as unknown as ApiClient;
  return ({ children }: { children: ReactNode }) => (
    <ApiClientProvider client={client}>{children}</ApiClientProvider>
  );
}

async function setupMe(fixture: Me): Promise<void> {
  tokenStore.save('a', 'r');
  await fetchMe(clientOf(fixture));
}

beforeEach(() => {
  localStorage.clear();
  clearMe();
});

afterEach(() => {
  tokenStore.clear();
});

/** 双旗标判定（各页原内联式：me?.teams.length > 1 / me?.tenants.length > 1）。 */
function flagsOf(me: Me | null): { multiTeam: boolean; multiTenant: boolean } {
  return {
    multiTeam: (me?.teams.length ?? 0) > 1,
    multiTenant: (me?.tenants.length ?? 0) > 1,
  };
}

describe('三档判定矩阵（design.md §3.2）', () => {
  it('档① 单租户单团队：multiTeam=false ∧ multiTenant=false（隐双级）', () => {
    expect(flagsOf(ONE_TEAM_ONE_TENANT)).toEqual({ multiTeam: false, multiTenant: false });
  });

  it('档② 单租户多团队：multiTeam=true ∧ multiTenant=false（显团队隐租户）', () => {
    expect(flagsOf(TWO_TEAMS_ONE_TENANT)).toEqual({ multiTeam: true, multiTenant: false });
  });

  it('档③ 多租户多团队：multiTeam=true ∧ multiTenant=true（显租户+团队；不变量⟹multiTeam 恒真）', () => {
    expect(flagsOf(TWO_TENANTS_TWO_TEAMS)).toEqual({ multiTeam: true, multiTenant: true });
  });

  it('me 未装载（null）：双旗标皆 false（(0 > 1) 口径，与各页原内联式一致）', () => {
    expect(flagsOf(null)).toEqual({ multiTeam: false, multiTenant: false });
    expect(resolveTeamName(null, 'tm-1')).toBe('—');
  });
});

describe("行内 join 与 '—' 约定（design.md §3.3）", () => {
  it('teamNameOf：me.teams 按 teamId join 取名；join 不中 / null / undefined → 「—」', () => {
    expect(resolveTeamName(TWO_TEAMS_ONE_TENANT, 'tm-2')).toBe('团队二');
    expect(resolveTeamName(TWO_TEAMS_ONE_TENANT, 'tm-x')).toBe('—');
    expect(resolveTeamName(TWO_TEAMS_ONE_TENANT, null)).toBe('—');
    expect(resolveTeamName(TWO_TEAMS_ONE_TENANT, undefined)).toBe('—');
  });

  it('tenantNameOf：经 me.teams[].tenantName 投影（行只带 teamId 的面）；不中 → 「—」', () => {
    expect(resolveTenantNameByTeam(TWO_TENANTS_TWO_TEAMS, 'tm-2')).toBe('租户二');
    expect(resolveTenantNameByTeam(TWO_TENANTS_TWO_TEAMS, 'tm-x')).toBe('—');
    expect(resolveTenantNameByTeam(TWO_TENANTS_TWO_TEAMS, null)).toBe('—');
  });

  it('tenantNameById：me.tenants 直 join 优先，回落 me.teams 反查 tenantName；不中 → 「—」', () => {
    // 直 join：行自带 tenantId 命中 me.tenants
    expect(resolveTenantNameById(TWO_TENANTS_TWO_TEAMS, 't-2')).toBe('租户二');
    // 回落：tenants 不含但 teams.tenantId 反查可得（投影缺口兜底）
    const fallbackOnly = makeMe({
      teams: [{ id: 'tm-1', tenantId: 't-9', tenantName: '幽灵租户', name: '团队一' }],
    });
    expect(resolveTenantNameById(fallbackOnly, 't-9')).toBe('幽灵租户');
    expect(resolveTenantNameById(TWO_TENANTS_TWO_TEAMS, 't-x')).toBe('—');
    expect(resolveTenantNameById(TWO_TENANTS_TWO_TEAMS, null)).toBe('—');
  });

  it('越界行（sessions 跨团队 grant 臂 teamId ∉ me.teams）→ 「—」（防探测口径）', () => {
    expect(resolveTeamName(ONE_TEAM_ONE_TENANT, 'tm-outsider')).toBe('—');
    expect(resolveTenantNameByTeam(ONE_TEAM_ONE_TENANT, 'tm-outsider')).toBe('—');
  });
});

describe('useOwnershipView 装配（hook 消费面）', () => {
  it('装载后返回双旗标与 join 函数，矩阵三档与纯函数一致', async () => {
    await setupMe(TWO_TEAMS_ONE_TENANT);
    const { result } = renderHook(() => useOwnershipView(), { wrapper: wrapperOf() });
    expect(result.current.multiTeam).toBe(true);
    expect(result.current.multiTenant).toBe(false);
    expect(result.current.teamNameOf('tm-2')).toBe('团队二');
    expect(result.current.teamNameOf('tm-x')).toBe('—');
    expect(result.current.tenantNameOf('tm-1')).toBe('租户一');
    expect(result.current.tenantNameById('t-1')).toBe('租户一');
    expect(result.current.tenantNameById('t-x')).toBe('—');
  });

  it('me 未装载：双旗标 false、join 恒「—」（登录前首帧形态）', () => {
    const { result } = renderHook(() => useOwnershipView(), { wrapper: wrapperOf() });
    expect(result.current.multiTeam).toBe(false);
    expect(result.current.multiTenant).toBe(false);
    expect(result.current.teamNameOf('tm-1')).toBe('—');
    expect(result.current.tenantNameOf('tm-1')).toBe('—');
    expect(result.current.tenantNameById('t-1')).toBe('—');
  });
});
