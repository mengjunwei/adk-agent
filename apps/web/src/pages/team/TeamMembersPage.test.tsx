// TeamMembersPage：列表 + 添加（本租户成员）+ 改角色 + 4705 保护可读 + 门控（A1 Task 5.2）。
import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TeamMembersPage } from '@/pages/team/TeamMembersPage';
import { makeMeFixture, orgError, pickSelectOption, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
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
    // 候选清单来自租户成员列表（UserSelector：搜索 + exclude 已在团成员，FE2 people 面板模式）
    await userEvent.click(screen.getByRole('button', { name: /鲍勃/ }));
    // 团队角色下拉只含团队级（r-1/r-2，不含租户级 tenant_admin）——antd 开下拉按可见文案断言
    fireEvent.mouseDown(screen.getByLabelText('团队角色').closest('.ant-select-selector')!);
    expect(await screen.findByText('团队管理员', { selector: '.ant-select-item-option-content' })).toBeInTheDocument();
    expect(screen.queryByText('租户管理员', { selector: '.ant-select-item-option-content' })).toBeNull();
    await pickSelectOption('团队角色', '团队成员');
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
    await userEvent.click(screen.getByRole('button', { name: /鲍勃/ }));
    await pickSelectOption('团队角色', '团队成员');
    await userEvent.click(screen.getByRole('button', { name: '添加' }));
    await waitFor(() => {
      // 错误条可读呈现（批5-1 antd Alert 断言面重写，按内容匹配）
      expect(screen.getAllByText(/成员必须先属于该租户/).length).toBeGreaterThan(0);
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
