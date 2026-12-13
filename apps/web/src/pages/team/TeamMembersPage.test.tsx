// TeamMembersPage：列表 + 添加（本租户成员）+ 改角色 + 4705 保护可读 + 门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TeamMembersPage } from '@/pages/team/TeamMembersPage';
import { makeMeFixture, orgError, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/teams/:teamId/members', route: '/teams/tm-1/members' };

const ROLES = [
  { id: 'r-1', code: 'team_admin', name: '团队管理员', scope: 2, builtin: true, menuPerms: [], resourcePerms: [] },
  { id: 'r-2', code: 'team_member', name: '团队成员', scope: 2, builtin: true, menuPerms: [], resourcePerms: [] },
  { id: 'r-3', code: 'tenant_admin', name: '租户管理员', scope: 1, builtin: true, menuPerms: [], resourcePerms: [] },
];

const MEMBERS = [
  {
    userId: 'u-a',
    username: 'alice',
    displayName: '爱丽丝',
    roleId: 'r-1',
    roleCode: 'team_admin',
    roleName: '团队管理员',
    joinedAt: '2026-01-01T00:00:00Z',
  },
];

const TENANT_CANDIDATES = [
  {
    userId: 'u-b',
    username: 'bob',
    displayName: '鲍勃',
    roleId: 'r-3',
    roleCode: 'tenant_member',
    roleName: '租户成员',
    joinedAt: '2026-01-02T00:00:00Z',
  },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TeamMembersPage', () => {
  it('渲染团队成员列表', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: { listTeamMembers: vi.fn().mockResolvedValue(MEMBERS), listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(screen.getByText('团队管理员')).toBeInTheDocument();
  });

  it('添加成员：候选限本租户成员，提交调 addTeamMember（userId + roleId）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    const addTeamMember = vi.fn().mockResolvedValue(undefined);
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: {
        listTeamMembers: vi.fn().mockResolvedValue([]),
        listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)),
        listTenantMembers: vi.fn().mockResolvedValue(TENANT_CANDIDATES),
        addTeamMember,
      },
    });
    await waitFor(() => expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('添加成员')[0]!);
    // 候选下拉来自租户成员列表（鲍勃），且不含已在团队的成员约束由后端把关
    const userSelect = screen.getByLabelText('候选成员') as HTMLSelectElement;
    await userEvent.selectOptions(userSelect, 'u-b');
    // 团队角色下拉只含团队级（r-1/r-2，不含租户级 tenant_admin）
    const roleOptions = Array.from((screen.getByLabelText('团队角色') as HTMLSelectElement).options).map(
      (o) => o.value,
    );
    expect(roleOptions).toContain('r-1');
    expect(roleOptions).not.toContain('r-3');
    await userEvent.selectOptions(screen.getByLabelText('团队角色'), 'r-2');
    await userEvent.click(screen.getByRole('button', { name: '添加' }));
    await waitFor(() => expect(addTeamMember).toHaveBeenCalledWith('tm-1', { userId: 'u-b', roleId: 'r-2' }));
  });

  it('添加非租户成员被拒 4705：错误条可读呈现', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    const addTeamMember = vi.fn().mockRejectedValue(orgError(4705, '成员必须先属于该租户'));
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: {
        listTeamMembers: vi.fn().mockResolvedValue([]),
        listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)),
        listTenantMembers: vi.fn().mockResolvedValue(TENANT_CANDIDATES),
        addTeamMember,
      },
    });
    await waitFor(() => expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('添加成员')[0]!);
    await userEvent.selectOptions(screen.getByLabelText('候选成员'), 'u-b');
    await userEvent.selectOptions(screen.getByLabelText('团队角色'), 'r-2');
    await userEvent.click(screen.getByRole('button', { name: '添加' }));
    await waitFor(() => {
      // 主区与弹窗各渲染一条（弹窗遮罩下的错误可见性）——按内容匹配
      const banners = screen.getAllByTestId('error-banner');
      expect(banners.some((b) => b.textContent?.includes('成员必须先属于该租户'))).toBe(true);
    });
  });

  it('无 team:manage_members 时操作入口不渲染（列表可读）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:team_members'] }));
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: { listTeamMembers: vi.fn().mockResolvedValue(MEMBERS), listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(screen.queryByText('添加成员')).not.toBeInTheDocument();
    expect(screen.queryByText('改角色')).not.toBeInTheDocument();
  });
});
