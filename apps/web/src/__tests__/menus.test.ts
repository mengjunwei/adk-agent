// 菜单注册表 × 权限码可见性（A1 Task 5.1 spec §9：菜单注册表 × 权限码的可见性）。
import { describe, expect, it } from 'vitest';
import { MENUS, visibleMenus } from '@/menus';
import type { Me } from '@/auth/meStore';

function makeMe(overrides: {
  isPlatformAdmin?: boolean;
  tenantPerms?: string[];
  teamPerms?: string[];
  withTenant?: boolean;
  withTeam?: boolean;
}): Me {
  const withTenant = overrides.withTenant ?? true;
  const withTeam = overrides.withTeam ?? true;
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: overrides.isPlatformAdmin ?? false,
    tenants: withTenant
      ? [{ id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: overrides.tenantPerms ?? [] }]
      : [],
    teams: withTeam
      ? [
          {
            id: 'tm-1',
            tenantId: 't-1',
            tenantName: '租户一',
            name: '团队一',
            roleCode: 'team_admin',
            roleName: '团队管理员',
            perms: overrides.teamPerms ?? [],
          },
        ]
      : [],
  };
}

describe('menus 注册表', () => {
  it('管理入口全部声明权限码与作用域（Skill/MCP/插件三合一后 13 项 + 附件库 1 项 = 14）', () => {
    expect(MENUS).toHaveLength(14);
    for (const node of MENUS) {
      // menu 码为常态；FE2 skill/MCP + 能力聚合入口可见性 = 列表可读资源码
      // （skill:read / mcp:read / skill:manage，规则页同 rules:manage 口径）
      expect(node.perm.startsWith('menu:') || node.perm.endsWith(':read') || node.perm.endsWith(':manage')).toBe(true);
      expect(['platform', 'tenant', 'team']).toContain(node.scope);
      expect(node.path).toBeTruthy();
    }
  });
});

describe('visible_menus_follow_perm_codes', () => {
  it('平台管理员可见平台菜单，普通用户不可见', () => {
    const admin = visibleMenus(makeMe({ isPlatformAdmin: true }), 't-1');
    expect(admin.map((m) => m.key)).toContain('tenants');
    expect(admin.map((m) => m.key)).toContain('accounts');
    const plain = visibleMenus(makeMe({ isPlatformAdmin: false }), 't-1');
    expect(plain.map((m) => m.key)).not.toContain('tenants');
    expect(plain.map((m) => m.key)).not.toContain('accounts');
  });

  it('租户菜单按当前租户 menu 码可见：有码出现且路径占位替换，无码隐藏', () => {
    const granted = visibleMenus(makeMe({ tenantPerms: ['menu:teams'] }), 't-1');
    const teams = granted.find((m) => m.key === 'teams');
    expect(teams?.path).toBe('/tenants/t-1/teams');
    expect(granted.find((m) => m.key === 'tenantMembers')).toBeUndefined();
  });

  it('团队菜单按任一团队 menu 码并集可见：有码出现且路径平路径无占位（FE-5），无码隐藏', () => {
    const granted = visibleMenus(makeMe({ teamPerms: ['menu:team_members'] }), 't-1');
    const members = granted.find((m) => m.key === 'teamMembers');
    expect(members?.path).toBe('/members');
    const denied = visibleMenus(makeMe({ teamPerms: [] }), 't-1');
    expect(denied.find((m) => m.key === 'teamMembers')).toBeUndefined();
  });

  it('FE-2 并集判码后：团队菜单不系团队上下文（无上下文仍按任一团队持码可见），租户菜单仍系当前租户', () => {
    // 团队域判定链已换 canAnyTeamPerm（任一团队持码并集）——无团队上下文不再整组隐藏
    const noTenant = visibleMenus(makeMe({ tenantPerms: ['menu:teams'], teamPerms: ['menu:team_members'] }), null);
    expect(noTenant.map((m) => m.key)).toEqual(['teamMembers']);
    // 有租户无团队上下文：租户菜单照常可见，团队菜单按并集（tm-1 持码）可见
    const noTeam = visibleMenus(makeMe({ tenantPerms: ['menu:teams'], teamPerms: ['menu:team_members'] }), 't-1');
    expect(noTeam.map((m) => m.key)).toContain('teams');
    expect(noTeam.map((m) => m.key)).toContain('teamMembers');
  });

  it('team_member 无 menu 码时仅见资源 read 码入口（FE3：provider:read → 模型供应商）', () => {
    const member = visibleMenus(makeMe({ tenantPerms: [], teamPerms: ['provider:read'] }), 't-1');
    // FE3 可见性设计：provider:read 持有者即见「模型供应商」入口（无专属 menu 码的资源页）
    expect(member.map((m) => m.key)).toEqual(['providers']);
  });
});

describe('visible_menus_attachments（item 316 G7 F-1：附件库入口复用 menu:sessions）', () => {
  it('「附件库」节点声明：label/路径/权限码/聚合标记', () => {
    const node = MENUS.find((m) => m.key === 'attachments');
    expect(node).toMatchObject({
      key: 'attachments',
      label: '附件库',
      path: '/attachments',
      perm: 'menu:sessions',
      scope: 'team',
      aggregate: true,
    });
  });

  it('任一团队持 menu:sessions → 附件库可见且排在会话入口之后（平路径无占位）', () => {
    const menus = visibleMenus(makeMe({ teamPerms: ['menu:sessions'] }), 't-1');
    const keys = menus.map((m) => m.key);
    expect(keys).toContain('attachments');
    expect(keys.indexOf('attachments')).toBe(keys.indexOf('sessionsList') + 1);
    expect(menus.find((m) => m.key === 'attachments')?.path).toBe('/attachments');
  });

  it('无 menu:sessions → 附件库不可见（fail-closed 负例）', () => {
    const denied = visibleMenus(makeMe({ teamPerms: ['provider:read', 'session:create'] }), 't-1');
    expect(denied.map((m) => m.key)).not.toContain('attachments');
  });

  it('平台管理员零码源 / 无团队上下文：附件库随会话入口同款可见', () => {
    const admin = visibleMenus(makeMe({ isPlatformAdmin: true, withTenant: false, withTeam: false }), null);
    expect(admin.map((m) => m.key)).toContain('attachments');
    const noCtx = visibleMenus(makeMe({ teamPerms: ['menu:sessions'] }), null);
    expect(noCtx.map((m) => m.key)).toContain('attachments');
  });
});

describe('visible_menus_aggregate_session_entry（终验缺陷修复：会话入口可见性）', () => {
  it('平台管理员（无租户/无团队、零码源）可见「会话」入口且路径无占位残留', () => {
    // 两链对齐锚：can() 对该形状 fail-open（页面可达），菜单入口同步放行
    const admin = visibleMenus(makeMe({ isPlatformAdmin: true, withTenant: false, withTeam: false }), null);
    const sessions = admin.find((m) => m.key === 'sessionsList');
    expect(sessions).toBeDefined();
    expect(sessions?.path).toBe('/sessions');
  });

  it('无团队上下文但任一团队持 menu:sessions → 可见（并集口径，不系当前团队）', () => {
    const noActiveTeam = visibleMenus(makeMe({ teamPerms: ['menu:sessions'] }), 't-1');
    expect(noActiveTeam.map((m) => m.key)).toContain('sessionsList');
    // 连租户上下文引用都为 null（未装载/无归属形状）时同样成立
    const noCtx = visibleMenus(makeMe({ teamPerms: ['menu:sessions'] }), null);
    expect(noCtx.map((m) => m.key)).toContain('sessionsList');
  });

  it('码源已下发（有租户）但零团队归属 → 「会话」不可见（无可列团队，负例）', () => {
    const zeroTeams = visibleMenus(makeMe({ withTeam: false, tenantPerms: ['menu:teams'] }), 't-1');
    expect(zeroTeams.map((m) => m.key)).not.toContain('sessionsList');
  });
});

describe('visible_menus_perm_any（能力管理三合一：任一命中语义）', () => {
  it('持任一码（skill:read / mcp:read / skill:manage）即见「能力管理」且占位替换', () => {
    for (const code of ['skill:read', 'mcp:read', 'skill:manage']) {
      const granted = visibleMenus(makeMe({ teamPerms: [code] }), 't-1');
      const cap = granted.find((m) => m.key === 'capabilities');
      expect(cap, `持 ${code} 应见入口`).toBeDefined();
      expect(cap?.path).toBe('/capabilities');
    }
  });

  it('三码皆无 → 「能力管理」隐藏（Skill/MCP/插件三入口不再单列）', () => {
    const denied = visibleMenus(makeMe({ teamPerms: ['session:create', 'provider:read'] }), 't-1');
    expect(denied.map((m) => m.key)).not.toContain('capabilities');
    expect(denied.map((m) => m.key)).not.toContain('skills');
    expect(denied.map((m) => m.key)).not.toContain('mcpServers');
    expect(denied.map((m) => m.key)).not.toContain('plugins');
  });
});

describe('visible_menus_team_union（item 45 FE-2：团队域入口并集判码）', () => {
  /** 双团队夹具：首团队/次团队权限集可分离（误杀修复锚的核心形状）。 */
  function makeTwoTeamMe(perms: { first: string[]; second: string[] }): Me {
    const base = makeMe({ teamPerms: perms.first });
    return {
      ...base,
      teams: [
        { ...base.teams[0]!, perms: [...perms.first] },
        {
          id: 'tm-2',
          tenantId: 't-1',
          tenantName: '租户一',
          name: '团队二',
          roleCode: 'team_admin',
          roleName: '团队管理员',
          perms: [...perms.second],
        },
      ],
    };
  }

  it('首团队缺码、次团队有码 → 入口可见（误杀修复锚：聚合端点本服务成员集语义）', () => {
    const menus = visibleMenus(makeTwoTeamMe({ first: [], second: ['provider:read'] }), 't-1');
    expect(menus.map((m) => m.key)).toContain('providers');
    // permAny 节点同款：首团队零码、次团队持 skill:read → 能力管理可见
    const cap = visibleMenus(makeTwoTeamMe({ first: ['session:create'], second: ['skill:read'] }), 't-1');
    expect(cap.map((m) => m.key)).toContain('capabilities');
  });

  it('两团队皆缺码 → 入口隐藏（fail-closed 负例）', () => {
    const denied = visibleMenus(makeTwoTeamMe({ first: ['session:create'], second: ['session:create'] }), 't-1');
    expect(denied.map((m) => m.key)).not.toContain('providers');
    expect(denied.map((m) => m.key)).not.toContain('capabilities');
    expect(denied.map((m) => m.key)).not.toContain('projects');
    expect(denied.map((m) => m.key)).not.toContain('teamMembers');
  });

  it('平台管理员（零团队零码源）→ 团队域入口可见（与 aggregate 会话入口同款口径）', () => {
    const admin = visibleMenus(makeMe({ isPlatformAdmin: true, withTenant: false, withTeam: false }), null);
    expect(admin.map((m) => m.key)).toContain('providers');
    expect(admin.map((m) => m.key)).toContain('teamMembers');
  });

  it('码源未下发（teams/tenants 均空、非平台管理员）→ fail-open 团队域入口可见（cortex 模式 6，与路由守卫两链对齐）', () => {
    const degraded = visibleMenus(makeMe({ withTenant: false, withTeam: false }), null);
    expect(degraded.map((m) => m.key)).toContain('providers');
    expect(degraded.map((m) => m.key)).toContain('capabilities');
  });

  it('码源已下发（有租户）但零团队归属 → 团队域入口隐藏（无可列团队，fail-closed 负例）', () => {
    const zeroTeams = visibleMenus(makeMe({ withTeam: false, tenantPerms: ['menu:teams'] }), 't-1');
    expect(zeroTeams.map((m) => m.key)).not.toContain('providers');
    expect(zeroTeams.map((m) => m.key)).not.toContain('teamMembers');
    expect(zeroTeams.map((m) => m.key)).not.toContain('capabilities');
  });
});

describe('visible_menus_flat_paths（item 45 FE-5：团队域路由平路径化）', () => {
  it('团队域入口 path 无 :teamId 占位（平路径），租户域仍按 :tenantId 替换', () => {
    const menus = visibleMenus(
      makeMe({
        tenantPerms: ['menu:teams'],
        teamPerms: ['menu:team_members', 'skill:read', 'provider:read', 'menu:projects'],
      }),
      't-1',
    );
    const pathOf = (key: string) => menus.find((m) => m.key === key)?.path;
    expect(pathOf('teamMembers')).toBe('/members');
    expect(pathOf('capabilities')).toBe('/capabilities');
    expect(pathOf('providers')).toBe('/providers');
    expect(pathOf('projects')).toBe('/projects');
    // 租户域占位替换不变（仍系租户上下文）
    expect(pathOf('teams')).toBe('/tenants/t-1/teams');
    expect(menus.every((m) => !(m.path ?? '').includes(':teamId'))).toBe(true);
  });
});
