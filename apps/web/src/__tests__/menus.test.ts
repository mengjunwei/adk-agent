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
  it('管理入口全部声明权限码与作用域（三缺页后 13 项）', () => {
    expect(MENUS).toHaveLength(13);
    for (const node of MENUS) {
      // menu 码为常态；FE2 skill/MCP 两页可见性 = 列表可读资源码（skill:read / mcp:read）；
      // 规则页可见性 = rules:manage（列表门控即 RULES_MANAGE，无 rules:read 码）
      expect(node.perm.startsWith('menu:') || node.perm.endsWith(':read') || node.perm.endsWith(':manage')).toBe(true);
      expect(['platform', 'tenant', 'team']).toContain(node.scope);
      expect(node.path).toBeTruthy();
    }
  });
});

describe('visible_menus_follow_perm_codes', () => {
  it('平台管理员可见平台菜单，普通用户不可见', () => {
    const admin = visibleMenus(makeMe({ isPlatformAdmin: true }), 't-1', null);
    expect(admin.map((m) => m.key)).toContain('tenants');
    expect(admin.map((m) => m.key)).toContain('accounts');
    const plain = visibleMenus(makeMe({ isPlatformAdmin: false }), 't-1', null);
    expect(plain.map((m) => m.key)).not.toContain('tenants');
    expect(plain.map((m) => m.key)).not.toContain('accounts');
  });

  it('租户菜单按当前租户 menu 码可见：有码出现且路径占位替换，无码隐藏', () => {
    const granted = visibleMenus(makeMe({ tenantPerms: ['menu:teams'] }), 't-1', null);
    const teams = granted.find((m) => m.key === 'teams');
    expect(teams?.path).toBe('/tenants/t-1/teams');
    expect(granted.find((m) => m.key === 'tenantMembers')).toBeUndefined();
  });

  it('团队菜单按当前团队 menu 码可见：有码出现且路径占位替换，无码隐藏', () => {
    const granted = visibleMenus(makeMe({ teamPerms: ['menu:team_members'] }), 't-1', 'tm-1');
    const members = granted.find((m) => m.key === 'teamMembers');
    expect(members?.path).toBe('/teams/tm-1/members');
    const denied = visibleMenus(makeMe({ teamPerms: [] }), 't-1', 'tm-1');
    expect(denied.find((m) => m.key === 'teamMembers')).toBeUndefined();
  });

  it('无上下文（无租户/无团队）时租户与团队菜单整体不可见', () => {
    const noTenant = visibleMenus(makeMe({ tenantPerms: ['menu:teams'], teamPerms: ['menu:team_members'] }), null, null);
    expect(noTenant).toHaveLength(0);
    // 有租户但无团队：团队菜单不可见，租户菜单可见
    const noTeam = visibleMenus(makeMe({ tenantPerms: ['menu:teams'], teamPerms: ['menu:team_members'] }), 't-1', null);
    expect(noTeam.map((m) => m.key)).toContain('teams');
    expect(noTeam.map((m) => m.key)).not.toContain('teamMembers');
  });

  it('team_member 无 menu 码时仅见资源 read 码入口（FE3：provider:read → 模型供应商）', () => {
    const member = visibleMenus(
      makeMe({ tenantPerms: [], teamPerms: ['session:create', 'provider:read', 'menu:sessions'] }),
      't-1',
      'tm-1',
    );
    // FE3 可见性设计：provider:read 持有者即见「模型供应商」入口（无专属 menu 码的资源页）
    expect(member.map((m) => m.key)).toEqual(['providers']);
  });
});
