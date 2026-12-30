// meStore：MeDto 解析与降级、当前租户/团队切换跟随、can 作用域判定（A1 Task 5.1）。
import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import { ApiClient } from '@/api/client';
import { ApiClientProvider } from '@/api/context';
import {
  DEAD_SCOPE_DEBOUNCE_MS,
  canAnyTeamPerm,
  clearMe,
  fetchMe,
  noteDeadScope,
  parseMe,
  resetDeadScopeForTest,
  useMe,
  usePerm,
} from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

/** MeDto 完整夹具：两租户，租户一一个团队、租户二无团队。 */
function meDtoFixture() {
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: ['menu:teams', 'menu:roles'] },
      { id: 't-2', name: '租户二', roleCode: 'tenant_member', roleName: '租户成员', perms: [] },
    ],
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: ['menu:team_members', 'session:create'],
      },
    ],
  };
}

function clientOf(getMe: unknown): ApiClient {
  return { getMe: vi.fn().mockResolvedValue(getMe) } as unknown as ApiClient;
}

function wrapperOf() {
  const client = { httpFetch: vi.fn() } as unknown as ApiClient;
  return { client, wrapper: ({ children }: { children: ReactNode }) => (
    <ApiClientProvider client={client}>{children}</ApiClientProvider>
  ) };
}

beforeEach(() => {
  localStorage.clear();
  clearMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('parseMe：MeDto 形状与 phase3 旧形状降级', () => {
  it('MeDto 形状完整解析（perms 数组元素非字符串过滤）', () => {
    const me = parseMe(meDtoFixture());
    expect(me?.tenants).toHaveLength(2);
    expect(me?.teams[0]?.perms).toEqual(['menu:team_members', 'session:create']);
  });

  it('phase3 旧形状 {userId, tenantId, username, isAdmin} 降级：无租户/团队上下文，isAdmin 映射平台标记', () => {
    const me = parseMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: true });
    expect(me).not.toBeNull();
    expect(me?.user.id).toBe('u-9');
    expect(me?.user.displayName).toBe('legacy');
    expect(me?.isPlatformAdmin).toBe(true);
    expect(me?.tenants).toHaveLength(0);
    expect(me?.teams).toHaveLength(0);
  });

  it('非对象 / 无 userId 无 user 的输入返回 null', () => {
    expect(parseMe(null)).toBeNull();
    expect(parseMe('nope')).toBeNull();
    expect(parseMe({ foo: 1 })).toBeNull();
  });
});

describe('fetchMe 装载与上下文归一', () => {
  it('装载 MeDto 后当前租户回落第一个，团队回落当前租户第一个', async () => {
    tokenStore.save('a', 'r');
    const client = clientOf(meDtoFixture());
    await fetchMe(client);
    const { result } = renderHook(() => useMe(), { wrapper: wrapperOf().wrapper });
    await waitFor(() => expect(result.current.me).not.toBeNull());
    const perm = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper }).result.current;
    expect(perm.currentTenant?.id).toBe('t-1');
    expect(perm.currentTeam?.id).toBe('tm-1');
  });

  it('无 token 时跳过拉取', async () => {
    const client = clientOf(meDtoFixture());
    await fetchMe(client);
    const { result } = renderHook(() => useMe(), { wrapper: wrapperOf().wrapper });
    expect(result.current.me).toBeNull();
  });

  it('拉取失败静默：me 保持 null 且 loading 复位', async () => {
    tokenStore.save('a', 'r');
    const client = { getMe: vi.fn().mockRejectedValue(new Error('网络异常')) } as unknown as ApiClient;
    await fetchMe(client);
    const { result } = renderHook(() => useMe(), { wrapper: wrapperOf().wrapper });
    expect(result.current.me).toBeNull();
    expect(result.current.loading).toBe(false);
  });

  it('localStorage 残留无效 ctx 归一：回落第一个租户与当前租户第一个团队', async () => {
    localStorage.setItem('adk.orgCtx', JSON.stringify({ tenantId: 'gone', teamId: 'gone-team' }));
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.currentTenant?.id).toBe('t-1');
    expect(result.current.currentTeam?.id).toBe('tm-1');
  });
});

describe('current_team_follows_tenant_switch', () => {
  it('切到无团队的租户二：current_team 置空；切回租户一：回落团队一', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.currentTenant?.id).toBe('t-1');
    act(() => result.current.setTenant('t-2'));
    expect(result.current.currentTenant?.id).toBe('t-2');
    expect(result.current.currentTeam).toBeNull();
    // ctx 已持久化且 teamId 为空（无团队可跟随）
    expect(JSON.parse(localStorage.getItem('adk.orgCtx') ?? '{}')).toEqual({ tenantId: 't-2', teamId: null });
    act(() => result.current.setTenant('t-1'));
    expect(result.current.currentTeam?.id).toBe('tm-1');
  });

  it('切租户时残留其他租户的团队引用被丢弃（不跨租户跟随）', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    act(() => result.current.setTeam('tm-1'));
    expect(result.current.currentTeam?.id).toBe('tm-1');
    // 直接把 ctx 写成「租户二 + 团队一」的非法组合，setTenant('t-2') 不得保留团队一
    act(() => result.current.setTenant('t-2'));
    expect(result.current.currentTeam).toBeNull();
  });

  it('setTeam 更新当前团队并持久化', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    act(() => result.current.setTeam('tm-1'));
    expect(result.current.currentTeam?.id).toBe('tm-1');
    expect(JSON.parse(localStorage.getItem('adk.orgCtx') ?? '{}').teamId).toBe('tm-1');
  });
});

describe('can：三作用域判定（spec §3.3 判定链）', () => {
  it('平台码看 isPlatformAdmin；租户码看当前租户权限集；团队码看当前团队合并权限集', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result, rerender } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('tenant:manage', 'platform')).toBe(false);
    expect(result.current.can('menu:teams', 'tenant')).toBe(true);
    expect(result.current.can('menu:tenant_members', 'tenant')).toBe(false);
    expect(result.current.can('menu:team_members', 'team')).toBe(true);
    expect(result.current.can('session:create', 'team')).toBe(true);
    expect(result.current.can('session:create', 'tenant')).toBe(false);
    // 平台管理员：平台码放行（平台码全集语义）
    tokenStore.save('a', 'r');
    await fetchMe(clientOf({ ...meDtoFixture(), isPlatformAdmin: true }));
    rerender();
    expect(result.current.can('tenant:manage', 'platform')).toBe(true);
  });
});

describe('can：码源未下发 fail-open vs 真无码 fail-closed（cortex 模式 6）', () => {
  it('phase3 降级 me（tenants/teams 空集）→ 租户/团队码不设闸放行（后端 403 兜底）', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false }));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('menu:teams', 'tenant')).toBe(true);
    expect(result.current.can('session:create', 'team')).toBe(true);
    // 平台码不受 fail-open 影响：isAdmin=false 恒 false
    expect(result.current.can('tenant:manage', 'platform')).toBe(false);
  });

  it('未登录（me=null）恒 false，不触发 fail-open', () => {
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('menu:teams', 'tenant')).toBe(false);
    expect(result.current.can('session:create', 'team')).toBe(false);
    expect(result.current.can('tenant:manage', 'platform')).toBe(false);
  });

  it('MeDto 有租户行但 perms 空集 = 真无码 → fail-closed 拦截', async () => {
    tokenStore.save('a', 'r');
    const fixture = meDtoFixture();
    await fetchMe(
      clientOf({
        ...fixture,
        tenants: [{ ...fixture.tenants[0], perms: [] }],
        teams: [{ ...fixture.teams[0], perms: [] }],
      }),
    );
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('menu:teams', 'tenant')).toBe(false);
    expect(result.current.can('menu:team_members', 'team')).toBe(false);
  });

  it('MeDto 有租户但无团队数据 = 团队码 fail-closed（无团队上下文）', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf({ ...meDtoFixture(), teams: [] }));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('menu:teams', 'tenant')).toBe(true);
    expect(result.current.can('menu:team_members', 'team')).toBe(false);
  });
});

describe('can：运行时防御（非法入参恒 false）', () => {
  it('空串 / 非字符串 code 恒 false，不抛错', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(meDtoFixture()));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.can('', 'tenant')).toBe(false);
    expect(result.current.can(123 as unknown as string, 'tenant')).toBe(false);
    expect(result.current.can(undefined as unknown as string, 'platform')).toBe(false);
  });
});

describe('canAnyTeamPerm / canAnyTeam（item 45 FE-2/FE-3：团队域并集判码单源）', () => {
  const twoTeamFixture = {
    ...meDtoFixture(),
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: [] as string[],
      },
      {
        id: 'tm-2',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队二',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: ['provider:read'],
      },
    ],
  };

  it('任一团队持任一码即 true（首团队缺码次团队有码不误杀）；全缺码 false', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(twoTeamFixture));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.canAnyTeam(['provider:read'])).toBe(true);
    expect(result.current.canAnyTeam(['provider:read', 'menu:projects'])).toBe(true);
    expect(result.current.canAnyTeam(['menu:projects'])).toBe(false);
  });

  it('运行时防御：码组全空 / 非字符串元素恒 false，不抛错', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf(twoTeamFixture));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.canAnyTeam([])).toBe(false);
    expect(result.current.canAnyTeam(['' as string, 123 as unknown as string])).toBe(false);
  });

  it('码源未下发（teams/tenants 均空）fail-open true；有租户零团队 fail-closed false', async () => {
    tokenStore.save('a', 'r');
    await fetchMe(clientOf({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false }));
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.canAnyTeam(['provider:read'])).toBe(true);
    tokenStore.save('a', 'r');
    await fetchMe(clientOf({ ...meDtoFixture(), teams: [] }));
    const { result: r2 } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(r2.current.canAnyTeam(['provider:read'])).toBe(false);
  });

  it('纯函数面：me=null 恒 false（未登录不触发 fail-open）；平台管理员零码源 true', () => {
    expect(canAnyTeamPerm(null, ['provider:read'])).toBe(false);
    expect(
      canAnyTeamPerm({ ...meDtoFixture(), isPlatformAdmin: true, tenants: [], teams: [] }, [
        'provider:read',
      ]),
    ).toBe(true);
  });
});

// ---- 批③缺陷配套：死租户自愈（404+3002 → noteDeadScope）----
describe('noteDeadScope：死租户自愈（清 last 系缓存 + 防抖刷 /me + 回落存活项）', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    resetDeadScopeForTest();
    vi.useRealTimers();
  });

  it('死 id 清缓存：值等于死 team id 的 adk.last* 键即时移除，其余键保留', () => {
    localStorage.setItem('adk.lastResourceTeamId', 'tm-dead');
    localStorage.setItem('adk.lastCreateTeam', 'tm-dead');
    localStorage.setItem('adk.lastProjectTeamId', 'tm-other');
    localStorage.setItem('adk.orgCtx', JSON.stringify({ tenantId: 't-dead', teamId: 'tm-dead' }));
    tokenStore.save('a', 'r');
    noteDeadScope(clientOf(meDtoFixture()), 'tm-dead');
    expect(localStorage.getItem('adk.lastResourceTeamId')).toBeNull();
    expect(localStorage.getItem('adk.lastCreateTeam')).toBeNull();
    // 非本次死域的残留键不动
    expect(localStorage.getItem('adk.lastProjectTeamId')).toBe('tm-other');
    // orgCtx 不在此列：由 normalizeCtx 归一（下例断言）
    expect(JSON.parse(localStorage.getItem('adk.orgCtx') ?? '{}').teamId).toBe('tm-dead');
  });

  it('防抖刷 /me 后上下文回落 /me 首个存活项（死租户/团队引用被 normalizeCtx 归一）', async () => {
    localStorage.setItem('adk.orgCtx', JSON.stringify({ tenantId: 't-dead', teamId: 'tm-dead' }));
    tokenStore.save('a', 'r');
    const client = clientOf(meDtoFixture());
    noteDeadScope(client, 'tm-dead');
    // 防抖窗口内尚未发 /me
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS - 1);
    expect(client.getMe).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    // 防抖到点：恰好一次 /me，装载后死引用回落存活项（租户二无团队→团队回落租户一团队一）
    expect(client.getMe).toHaveBeenCalledTimes(1);
    const { result } = renderHook(() => usePerm(), { wrapper: wrapperOf().wrapper });
    expect(result.current.currentTenant?.id).toBe('t-1');
    expect(result.current.currentTeam?.id).toBe('tm-1');
    expect(JSON.parse(localStorage.getItem('adk.orgCtx') ?? '{}')).toEqual({
      tenantId: 't-1',
      teamId: 'tm-1',
    });
  });

  it('失败风暴合并：同窗口多个 404+3002 通知只刷一次 /me', async () => {
    tokenStore.save('a', 'r');
    const client = clientOf(meDtoFixture());
    noteDeadScope(client, 'tm-dead');
    noteDeadScope(client, 't-dead');
    noteDeadScope(client, null);
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS);
    expect(client.getMe).toHaveBeenCalledTimes(1);
  });

  it('在途期间到达的通知合并为积压，刷新完成后补一轮（覆盖刷新间隙的新通知）', async () => {
    tokenStore.save('a', 'r');
    let resolveGet!: () => void;
    const getMe = vi.fn(
      () =>
        new Promise<unknown>((resolve) => {
          resolveGet = () => resolve(meDtoFixture());
        }) as Promise<unknown>,
    );
    const client = { getMe } as unknown as ApiClient;
    noteDeadScope(client, 'tm-dead');
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS);
    expect(getMe).toHaveBeenCalledTimes(1); // 首轮在途
    noteDeadScope(client, 'tm-dead'); // 在途期间新通知 → 积压
    resolveGet();
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS);
    // 积压通知补一轮，且不发散（仅两轮）
    expect(getMe).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS * 2);
    expect(getMe).toHaveBeenCalledTimes(2);
  });
});
