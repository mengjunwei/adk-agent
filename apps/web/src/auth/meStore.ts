// me 状态与权限上下文（A1 Task 5.1）：外部 store（useSyncExternalStore，无新依赖）。
//
// 数据源：GET /api/auth/me（spec §5.3 MeDto——tenants[].perms 为租户作用域权限集、
// teams[].perms 为合并后的团队作用域权限集；前端菜单/路由/按钮显隐唯一依据）。
//
// item 45 FE-6（D-3 拍板：语境整体退役）：组织上下文切换器退役后，持久化的
// currentTenant/currentTeam 语境（原 localStorage adk.orgCtx + setTenant/setTeam）
// 已无任何消费方——团队域改为聚合读面并集判码（canAnyTeamPerm）与平路径路由，
// 本 store 只保留 me/loading 与权限判定；adk.orgCtx 不再读写，历史残留键在
// fetchMe/clearMe 一次性迁移清除（死租户自愈链 noteDeadScope 原样保留：清
// adk.last* 死 id 缓存 + 防抖重拉 /me，me 投影刷新即收敛）。
//
// 契约降级：main 现状 /api/auth/me 仍为 phase3 形状 {userId, tenantId, username,
// isAdmin}（MeDto 属后端 Task 4.4）——parseMe 识别旧形状并降级为「无租户/团队
// 上下文、平台菜单按 isAdmin 映射」的最小 Me，待后端升级后自动走 MeDto 分支。
import { useCallback, useSyncExternalStore } from 'react';
import { useApi, type ApiClient } from '@/api/context';
import type { MeDto, MeTeam, MeTenant } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

export type Me = MeDto;
export type PermScopeName = 'platform' | 'tenant' | 'team';

export interface PermContext {
  me: Me | null;
  can(code: string, scope: PermScopeName): boolean;
  /** 团队域并集判码（GLOBALVIEW aggregate 口径）：任一团队持任一码 ∪ 平台管理员 ∪ fail-open */
  canAnyTeam(codes: ReadonlyArray<string>): boolean;
}

export interface MeState {
  me: Me | null;
  loading: boolean;
}

// ---- 模块级 store ----

/** 已退役的组织语境键（item 45 FE-6/D-3）：不再读写；历史残留由 fetchMe/clearMe
 * 迁移清除（无消费方，直接丢弃——团队域已聚合/平路径，租户域锚首个租户）。 */
const LEGACY_ORG_CTX_KEY = 'adk.orgCtx';

function clearLegacyOrgCtx(): void {
  try {
    localStorage.removeItem(LEGACY_ORG_CTX_KEY);
  } catch {
    // localStorage 不可用：跳过迁移清理（该键本就不再被读取）
  }
}

let state: MeState = {
  me: null,
  loading: false,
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

// ---- 拉取与清理 ----

/** 拉 /api/auth/me 并装载（幂等；登录后与刷新页面各调一次）。 */
export async function fetchMe(client: ApiClient): Promise<void> {
  if (!tokenStore.accessToken) return;
  setState({ loading: true });
  try {
    const raw = await client.getMe();
    const me = parseMe(raw);
    if (me) {
      // FE-6 迁移：装载成功即清除已退役的 adk.orgCtx 残留键（不再读取其内容）
      clearLegacyOrgCtx();
      setState({ me, loading: false });
    } else {
      setState({ loading: false });
    }
  } catch {
    // 拉取失败静默：me 保持 null（界面按无权限降级），下轮 refresh 重试
    setState({ loading: false });
  }
}

/** 登出清理：me 归零 + 清已退役 orgCtx 残留键。 */
export function clearMe(): void {
  clearLegacyOrgCtx();
  setState({ me: null });
}

// ---- 死租户自愈（批③缺陷配套：404+3002 防探测合并语义的 meStore 封装面）----
//
// 成员侧租户/团队/会话域端点在所属租户被停用/删除后返回 HTTP 404 + code=3002（无
// 新码）。baseClient（client.ts）中央响应链探测到该形态后经 noteDeadScope 通知本
// 模块：清 adk.last* 死 id 缓存键 + 防抖重拉 /me——死租户已从 me 投影消失，刷新
// 后的 me 即收敛（遗留 adk.orgCtx 键由 fetchMe 迁移清理兜底）。原请求不重试（重试
// 只会再次 404），调用方照常收到 ApiError 自行呈现。
//
// 防抖语义：一次失败风暴（并发多请求同时 3002）只刷一次 /me——排队中/在途期间的
// 后续通知全部合并；在途完成后若仍有积压通知，再补一轮（不发散：/me 属认证域，
// 自身不会 3002，风暴收敛有界）。

export const DEAD_SCOPE_DEBOUNCE_MS = 400;

let deadScopeTimer: ReturnType<typeof setTimeout> | null = null;
let deadScopeInFlight = false;
let deadScopePending = false;

/** 清 last 系缓存键（adk.last* 前缀、值为裸字符串 id）：值等于死 id 的键整体移除，
 * 其余键保留（非本次死域的残留不动）。orgCtx 已随 FE-6 退役（不在本列；残留键由
 * fetchMe 迁移清理）。 */
function clearLastKeysFor(deadId: string | null): void {
  if (!deadId) return;
  try {
    const doomed: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k !== null && k.startsWith('adk.last') && localStorage.getItem(k) === deadId) {
        doomed.push(k);
      }
    }
    for (const k of doomed) localStorage.removeItem(k);
  } catch {
    // localStorage 不可用：跳过缓存清理（me 刷新仍由 fetchMe 兜住）
  }
}

/** 死租户通知入口（client.ts 中央响应链调用）：即时清死 id 缓存键 + 防抖刷 /me。 */
export function noteDeadScope(client: ApiClient, deadId: string | null): void {
  clearLastKeysFor(deadId);
  if (deadScopeInFlight) {
    // 在途：风暴合并；完成后由 finally 补一轮（覆盖刷新期间到达的新通知）
    deadScopePending = true;
    return;
  }
  if (deadScopeTimer !== null) return; // 已排队：风暴合并
  deadScopeTimer = setTimeout(() => {
    deadScopeTimer = null;
    deadScopeInFlight = true;
    void fetchMe(client).finally(() => {
      deadScopeInFlight = false;
      if (deadScopePending) {
        deadScopePending = false;
        noteDeadScope(client, null);
      }
    });
  }, DEAD_SCOPE_DEBOUNCE_MS);
}

/** 测试复位：清排队计时器与在途/积压标记（用例间防泄漏）。 */
export function resetDeadScopeForTest(): void {
  if (deadScopeTimer !== null) {
    clearTimeout(deadScopeTimer);
    deadScopeTimer = null;
  }
  deadScopeInFlight = false;
  deadScopePending = false;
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
 * 团队域并集判码（GLOBALVIEW aggregate 口径，item 45 FE-2/FE-3 两链对齐唯一源）：
 * 任一团队持任一码 ∪ 平台管理员 ∪ 码源未下发 fail-open（cortex 模式 6）。
 * menus.ts 团队域节点可见性与路由/区块守卫（RequirePerm.permAny）共用本函数——
 * 聚合读端点本就按成员集语义服务（服务端强制过滤兜底），入口判定不再系于
 * currentTeam（多团队用户首团队缺码、次团队有码不再被误杀）。
 * 运行时防御与 can 同款：非字符串/空 code 恒不命中；codes 全空恒 false。
 */
export function canAnyTeamPerm(me: Me | null, codes: ReadonlyArray<string>): boolean {
  const safe = Array.isArray(codes)
    ? codes.filter((c) => typeof c === 'string' && c.length > 0)
    : [];
  if (safe.length === 0) return false;
  if (me?.isPlatformAdmin === true) return true;
  // 码源未下发不设闸（与 can() 团队域同款 fail-open，后端强制兜底）
  if (me != null && me.teams.length === 0 && me.tenants.length === 0) return true;
  return me?.teams.some((t) => safe.some((c) => t.perms.includes(c))) ?? false;
}

/**
 * 权限上下文钩子：me 与权限判定（item 45 FE-6：currentTenant/currentTeam 语境
 * 与 setTenant/setTeam 已整体退役——不再暴露组织上下文对象）。
 * can 判定与 spec §3.3 判定链一致：平台码看 isPlatformAdmin（无隐式旁路）；
 * 租户码看首个租户权限集（无租户切换语境后的稳定回落，等价原 normalizeCtx 首帧）；
 * 团队码走并集判码（canAnyTeamPerm，与菜单/路由/按钮同源）。
 * 异常态（cortex 模式 6 fail-open）：该域码源未下发（tenants/teams 为空且 me 已装载）
 * 时租户/团队码不设闸——后端强制兜底，见 can 内注释。
 */
export function usePerm(): PermContext {
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const { me } = snapshot;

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
        return me?.tenants[0]?.perms.includes(code) ?? false;
      }
      // 团队域：并集判码（FE-2 起与 RequirePerm permAny 同源；FE-6 后无 currentTeam 锚）
      return canAnyTeamPerm(me, [code]);
    },
    [me],
  );

  const canAnyTeam = useCallback((codes: ReadonlyArray<string>) => canAnyTeamPerm(me, codes), [me]);

  return {
    me,
    can,
    canAnyTeam,
  };
}
