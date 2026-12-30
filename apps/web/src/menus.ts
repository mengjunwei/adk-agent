// 菜单注册表（A1 Task 5.1 / spec §7）：静态声明 key/perm/scope/path/label/children。
// 侧栏导航由 visibleMenus(me, tenantId, teamId) 渲染；路由用 <RequirePerm> 守卫；
// 页内按钮用 usePerm().can。平台节点看 isPlatformAdmin；租户节点看当前租户权限码；
// 团队节点看任一团队持码并集（item 45 FE-2：聚合读端点本服务成员集语义，入口不再
// 系 currentTeam——canAnyTeamPerm 单源，与路由/按钮守卫两链对齐）。
// path 的 :tenantId / :teamId 占位按当前上下文替换。
import { canAnyTeamPerm } from '@/auth/meStore';
import type { Me } from '@/auth/meStore';

export type MenuScope = 'platform' | 'tenant' | 'team';

export interface MenuNode {
  key: string;
  label: string;
  /** 路由模板：:tenantId / :teamId 占位由 visibleMenus 按当前上下文替换 */
  path?: string;
  perm: string;
  /** 任一命中即可见（cortex 合并入口 perm 数组同款语义）；缺省按 perm 单码判定 */
  permAny?: string[];
  scope: MenuScope;
  children?: MenuNode[];
  /**
   * GLOBALVIEW 跨团队聚合读面标记（QA-DEF-P3-GLOBALVIEW 同名口径）：标示本节点
   * 数据面为跨团队聚合读端点（path 无 :teamId 语境语义）。item 45 FE-2 后团队域
   * 可见性已统一为并集判码（任一团队持码 ∪ 平台管理员 ∪ fail-open，见
   * canAnyTeamPerm）——本字段不再参与判定，保留为聚合读面标记供 P3 路由平路径
   * 化（D-4）识别 path 去参面。
   */
  aggregate?: boolean;
}

export const MENUS: MenuNode[] = [
  // 会话管理页（导航重设计形态①——owner 拍板：菜单入口+列表页，侧栏会话区退役；
  // 聚合数据面跨团队）。perm 用目录真实菜单码 menu:sessions（33 码目录会话域无
  // session:read——投影永不携带，判之恒隐即终验缺陷根因）；aggregate=入口不系于
  // 当前团队上下文（列表端点纯成员语义，码源未下发与平台管理员同 can() 放行口径）
  { key: 'sessionsList', label: '会话', path: '/sessions', perm: 'menu:sessions', scope: 'team', aggregate: true },
  // 平台域（isPlatformAdmin）
  { key: 'tenants', label: '租户管理', path: '/platform/tenants', perm: 'menu:tenants', scope: 'platform' },
  { key: 'accounts', label: '账号管理', path: '/platform/accounts', perm: 'menu:accounts', scope: 'platform' },
  // 租户域（当前租户权限码）
  { key: 'teams', label: '团队管理', path: '/tenants/:tenantId/teams', perm: 'menu:teams', scope: 'tenant' },
  { key: 'tenantMembers', label: '租户成员', path: '/tenants/:tenantId/members', perm: 'menu:tenant_members', scope: 'tenant' },
  { key: 'roles', label: '角色管理', path: '/tenants/:tenantId/roles', perm: 'menu:roles', scope: 'tenant' },
  { key: 'auditLogs', label: '审计日志', path: '/tenants/:tenantId/audit-logs', perm: 'audit:read', scope: 'tenant' },
  { key: 'rules', label: '规则管理', path: '/tenants/:tenantId/rules', perm: 'rules:manage', scope: 'tenant' },
  { key: 'schedules', label: '定时任务', path: '/tenants/:tenantId/schedules', perm: 'scheduler:manage', scope: 'tenant' },
  // 团队域（当前团队合并权限码）
  { key: 'teamMembers', label: '团队成员', path: '/teams/:teamId/members', perm: 'menu:team_members', scope: 'team' },
  // FE2：skill/MCP + W-NEW-13 插件三页并一入口（cortex 形态借面：单页聚合 tab——
  // /teams/:teamId/capabilities 内嵌原三页，旧三路由 redirect 保深链）。permAny=
  // 任一命中即见入口（cortex route perm 数组同款）；页内 tab 无码者由各页自身
  // 接口 fail-closed 兜底。代表 perm 取 skill:read（注册表形状断言锚）
  {
    key: 'capabilities',
    label: '能力管理',
    path: '/teams/:teamId/capabilities',
    perm: 'skill:read',
    permAny: ['skill:read', 'mcp:read', 'skill:manage'],
    scope: 'team',
  },
  { key: 'providers', label: '模型供应商', path: '/teams/:teamId/providers', perm: 'provider:read', scope: 'team' },
  { key: 'projects', label: '项目管理', path: '/teams/:teamId/projects', perm: 'menu:projects', scope: 'team' },
];

/** 节点判定码集：permAny 任一命中语义（缺省回落 [perm] 单码）。 */
function codesOf(node: MenuNode): ReadonlyArray<string> {
  return node.permAny ?? [node.perm];
}

function tenantPermsOf(me: Me | null, tenantId: string | null): ReadonlySet<string> {
  if (me == null || tenantId == null) return new Set();
  const t = me.tenants.find((x) => x.id === tenantId);
  return new Set(t?.perms ?? []);
}

/**
 * 按权限码过滤出可见菜单，并把路径占位替换为当前上下文 id。
 * 租户节点在无对应租户上下文时整体不可见；团队节点（item 45 FE-2）按任一团队
 * 持码并集判码——不系当前团队上下文（canAnyTeamPerm：并集 ∪ 平台管理员 ∪
 * fail-open），无团队上下文时入口同样成立。
 */
export function visibleMenus(me: Me | null, tenantId: string | null, teamId: string | null): MenuNode[] {
  const tenantPerms = tenantPermsOf(me, tenantId);
  return MENUS.flatMap((node) => {
    const ok =
      node.scope === 'platform'
        ? me?.isPlatformAdmin === true
        : node.scope === 'tenant'
          ? tenantPerms.has(node.perm)
          : // 团队域并集判码（FE-2，与路由/按钮守卫同源）：聚合端点按成员集语义
            // 服务，入口不系 currentTeam；platform admin / fail-open 同 aggregate
            // 会话入口既有口径
            canAnyTeamPerm(me, codesOf(node));
    if (!ok) return [];
    const path = node.path
      ?.replace(':tenantId', tenantId ?? '')
      .replace(':teamId', teamId ?? '');
    return [{ ...node, path }];
  });
}
