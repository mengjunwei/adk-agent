// me 状态与权限上下文（A1 Task 5.1）：外部 store（useSyncExternalStore，无新依赖）。
//
// 数据源：GET /api/auth/me（spec §5.3 MeDto——tenants[].perms 为租户作用域权限集、
// teams[].perms 为合并后的团队作用域权限集；前端菜单/路由/按钮显隐唯一依据）。
// 当前租户 / 团队存 localStorage（spec §7）；切租户后 current_team 跟随
// （原团队不属于新租户时回落新租户第一个团队，无团队则置空）。
//
// 契约降级：main 现状 /api/auth/me 仍为 phase3 形状 {userId, tenantId, username,
// isAdmin}（MeDto 属后端 Task 4.4）——parseMe 识别旧形状并降级为「无租户/团队上下文、
// 平台菜单按 isAdmin 映射」的最小 Me，待后端升级后自动走 MeDto 分支。
import { useCallback, useSyncExternalStore } from 'react';
import { useApi, type ApiClient } from '@/api/context';
import type { MeDto, MeTeam, MeTenant } from '@/api/types/org';
import { tokenStore } from '@/auth/tokenStore';

export type Me = MeDto;
export type PermScopeName = 'platform' | 'tenant' | 'team';

export interface PermContext {
  me: Me | null;
  currentTenant: MeTenant | null;
  currentTeam: MeTeam | null;
  setTenant(id: string): void;
  setTeam(id: string): void;
  can(code: string, scope: PermScopeName): boolean;
  teamPerms: ReadonlySet<string>;
  tenantPerms: ReadonlySet<string>;
}

export interface MeState {
  me: Me | null;
  loading: boolean;
  tenantId: string | null;
  teamId: string | null;
}

// ---- 模块级 store ----

const ORG_CTX_KEY = 'adk.orgCtx';

interface StoredCtx {
  tenantId: string | null;
  teamId: string | null;
}

function readStoredCtx(): StoredCtx {
  try {
    const raw = localStorage.getItem(ORG_CTX_KEY);
    if (!raw) return { tenantId: null, teamId: null };
    const parsed = JSON.parse(raw) as Partial<StoredCtx>;
    return {
      tenantId: typeof parsed.tenantId === 'string' ? parsed.tenantId : null,
      teamId: typeof parsed.teamId === 'string' ? parsed.teamId : null,
    };
  } catch {
    return { tenantId: null, teamId: null };
  }
}

function writeCtx(ctx: StoredCtx): void {
  try {
    localStorage.setItem(ORG_CTX_KEY, JSON.stringify(ctx));
  } catch {
    // localStorage 不可用：仅本次会话内生效
  }
}

let state: MeState = {
  me: null,
  loading: false,
  ...readStoredCtx(),
};

const listeners = new Set<() => void>();

function setState(patch: Partial<MeState>): void {
  state = { ...state, ...patch };
  for (const l of listeners) l();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot(): MeState {
  return state;
}

function firstTenantOf(me: Me, tenantId: string | null): MeTenant | null {
  return me.tenants.find((t) => t.id === tenantId) ?? me.tenants[0] ?? null;
}

function firstTeamOf(me: Me, tenantId: string | null, teamId: string | null): MeTeam | null {
  const ofTenant = tenantId == null ? me.teams : me.teams.filter((t) => t.tenantId === tenantId);
  return ofTenant.find((t) => t.id === teamId) ?? ofTenant[0] ?? null;
}

/** me 装载 / 上下文变化后归一 localStorage 残留 ctx：无效引用回落第一个可用项。 */
function normalizeCtx(me: Me, tenantId: string | null, teamId: string | null): StoredCtx {
  const tenant = firstTenantOf(me, tenantId);
  const team = firstTeamOf(me, tenant?.id ?? null, teamId);
  // team 必须挂在当前租户下（current_team 跟随租户）
  const teamOk = team != null && tenant != null && team.tenantId === tenant.id;
  return {
    tenantId: tenant?.id ?? null,
    teamId: teamOk ? team.id : null,
  };
}

// ---- MeDto 解析（MeDto 形状校验 + phase3 旧形状降级）----

function asStringArray(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

export function parseMe(raw: unknown): Me | null {
  if (raw === null || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  // MeDto 分支（spec §5.3）：user + tenants + teams 齐备
  const user = r.user;
  if (
    user !== null &&
    typeof user === 'object' &&
    Array.isArray(r.tenants) &&
    Array.isArray(r.teams)
  ) {
    const u = user as Record<string, unknown>;
    if (typeof u.id !== 'string') return null;
    const username = typeof u.username === 'string' ? u.username : '';
    return {
      user: {
        id: u.id,
        username,
        displayName: typeof u.displayName === 'string' && u.displayName ? u.displayName : username,
      },
      isPlatformAdmin: r.isPlatformAdmin === true,
      tenants: (r.tenants as unknown[]).flatMap((t) => {
        if (t === null || typeof t !== 'object') return [];
        const o = t as Record<string, unknown>;
        if (typeof o.id !== 'string' || typeof o.name !== 'string') return [];
        const tenant: MeTenant = {
          id: o.id,
          name: o.name,
          roleCode: typeof o.roleCode === 'string' ? o.roleCode : '',
          roleName: typeof o.roleName === 'string' ? o.roleName : '',
          perms: asStringArray(o.perms),
        };
        return [tenant];
      }),
      teams: (r.teams as unknown[]).flatMap((t) => {
        if (t === null || typeof t !== 'object') return [];
        const o = t as Record<string, unknown>;
        if (typeof o.id !== 'string' || typeof o.tenantId !== 'string' || typeof o.name !== 'string')
          return [];
        const team: MeTeam = {
          id: o.id,
          tenantId: o.tenantId,
          tenantName: typeof o.tenantName === 'string' ? o.tenantName : '',
          name: o.name,
          roleCode: typeof o.roleCode === 'string' ? o.roleCode : '',
          roleName: typeof o.roleName === 'string' ? o.roleName : '',
          perms: asStringArray(o.perms),
        };
        return [team];
      }),
    };
  }
  // phase3 旧形状降级：{userId, tenantId, username, isAdmin}——无 authz 汇总，
  // 租户/团队上下文为空（管理菜单不可见），平台菜单按 isAdmin 映射可见
  if (typeof r.userId === 'string') {
    const username = typeof r.username === 'string' ? r.username : '';
    return {
      user: { id: r.userId, username, displayName: username },
      isPlatformAdmin: r.isAdmin === true,
      tenants: [],
      teams: [],
    };
  }
  return null;
}

// ---- 拉取与切换 ----

/** 拉 /api/auth/me 并装载（幂等；登录后与刷新页面各调一次）。 */
export async function fetchMe(client: ApiClient): Promise<void> {
  if (!tokenStore.accessToken) return;
  setState({ loading: true });
  try {
    const raw = await client.getMe();
    const me = parseMe(raw);
    if (me) {
      const ctx = normalizeCtx(me, state.tenantId, state.teamId);
      setState({ me, tenantId: ctx.tenantId, teamId: ctx.teamId, loading: false });
      writeCtx(ctx);
    } else {
      setState({ loading: false });
    }
  } catch {
    // 拉取失败静默：me 保持 null（界面按无权限降级），下轮 refresh 重试
    setState({ loading: false });
  }
}

/** 登出清理：me 与上下文归零（localStorage 保留无害——下次装载按 me 归一）。 */
export function clearMe(): void {
  setState({ me: null, tenantId: null, teamId: null });
}

// ---- React 绑定 ----

/** me 状态钩子：me / loading / refresh（变更成功后重拉入口）。 */
export function useMe(): { me: Me | null; loading: boolean; refresh(): Promise<void> } {
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const client = useApi();
  const refresh = useCallback(() => fetchMe(client), [client]);
  return { me: snapshot.me, loading: snapshot.loading, refresh };
}

/**
 * 权限上下文钩子：当前租户/团队、切换器动作、权限判定。
 * can 判定与 spec §3.3 判定链一致：平台码看 isPlatformAdmin（无隐式旁路）；
 * 租户码看当前租户权限集；团队码看当前团队合并权限集（服务端已合并租户级角色码）。
 * 异常态（cortex 模式 6 fail-open）：该域码源未下发（tenants/teams 为空且 me 已装载）
 * 时租户/团队码不设闸——后端强制兜底，见 can 内注释。
 */
export function usePerm(): PermContext {
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const { me, tenantId, teamId } = snapshot;

  const currentTenant = me ? firstTenantOf(me, tenantId) : null;
  const currentTeam = me ? firstTeamOf(me, currentTenant?.id ?? null, teamId) : null;

  const setTenant = useCallback((id: string) => {
    const cur = state.me;
    if (!cur) return;
    // current_team 跟随租户：原团队不属于新租户时回落新租户第一个团队（无则空）
    const nextTenant = firstTenantOf(cur, id);
    const team = firstTeamOf(cur, nextTenant?.id ?? null, state.teamId);
    const teamOk = team != null && nextTenant != null && team.tenantId === nextTenant.id;
    setState({ tenantId: nextTenant?.id ?? null, teamId: teamOk ? team.id : null });
    writeCtx({ tenantId: nextTenant?.id ?? null, teamId: teamOk ? team.id : null });
  }, []);

  const setTeam = useCallback((id: string) => {
    setState({ teamId: id });
    writeCtx({ tenantId: state.tenantId, teamId: id });
  }, []);

  const tenantPerms = new Set(currentTenant?.perms ?? []);
  const teamPerms = new Set(currentTeam?.perms ?? []);

  const can = useCallback(
    (code: string, scope: PermScopeName): boolean => {
      // 运行时防御（cortex 模式 1 hasPerm 同款语义）：非法/非字符串/空 code 恒 false
      if (typeof code !== 'string' || code.length === 0) return false;
      if (scope === 'platform') return me?.isPlatformAdmin === true;
      // 码源未下发不设闸（cortex 模式 6 fail-open，对齐 org-permission-frontend-design.md:26-27/121）：
      // 该域无任何上下文数据 = 引擎未装配（/me 尚无 authz 汇总或用户无该域归属）→ 放行走旧口径，
      // 后端 require_perm / 资源端点强制 403 兜底、错误条可读——避免误报「功能消失」。
      if (scope === 'tenant') {
        if (me != null && me.tenants.length === 0) return true;
        return currentTenant?.perms.includes(code) ?? false;
      }
      if (me != null && me.teams.length === 0 && me.tenants.length === 0) return true;
      return currentTeam?.perms.includes(code) ?? false;
    },
    [me, currentTenant, currentTeam],
  );

  return { me, currentTenant, currentTeam, setTenant, setTeam, can, teamPerms, tenantPerms };
}
