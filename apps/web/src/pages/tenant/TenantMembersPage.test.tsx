// TenantMembersPage：列表 + 添加（建号语义）+ 改角色 4701 保护可读 + 门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TenantMembersPage } from '@/pages/tenant/TenantMembersPage';
import { makeMeFixture, orgError, pickSelectOption, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/members', route: '/tenants/t-1/members' };

const ROLES = [
  { id: 'r-1', code: 'tenant_admin', name: '租户管理员', scope: 1, builtin: true, menuPerms: [], resourcePerms: [] },
  { id: 'r-2', code: 'tenant_member', name: '租户成员', scope: 1, builtin: true, menuPerms: [], resourcePerms: [] },
  { id: 'r-3', code: 'team_admin', name: '团队管理员', scope: 2, builtin: true, menuPerms: [], resourcePerms: [] },
];

const MEMBERS = [
  {
    userId: 'u-a',
    username: 'alice',
    displayName: '爱丽丝',
    roleId: 'r-1',
    roleCode: 'tenant_admin',
    roleName: '租户管理员',
    joinedAt: '2026-01-01T00:00:00Z',
  },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TenantMembersPage', () => {
  it('渲染成员列表（成员/用户名/角色）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: { listTenantMembers: vi.fn().mockResolvedValue(MEMBERS), listRoles: vi.fn().mockResolvedValue(ROLES) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(screen.getByText('alice')).toBeInTheDocument();
    expect(screen.getByText('租户管理员')).toBeInTheDocument();
  });

  it('添加成员：提交调 addTenantMember（含 roleCode；密码空省略）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    const addTenantMember = vi.fn().mockResolvedValue(undefined);
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: {
        listTenantMembers: vi.fn().mockResolvedValue([]),
        listRoles: vi.fn().mockResolvedValue(ROLES),
        addTenantMember,
      },
    });
    await waitFor(() => expect(screen.getByText('添加成员')).toBeInTheDocument());
    await userEvent.click(screen.getAllByText('添加成员')[0]!);
    await userEvent.type(screen.getByLabelText('用户名'), 'bob');
    await userEvent.type(screen.getByLabelText('初始密码'), 'pw-123456');
    await pickSelectOption('角色', '租户成员');
    await userEvent.click(screen.getByRole('button', { name: '添加' }));
    await waitFor(() =>
      expect(addTenantMember).toHaveBeenCalledWith('t-1', {
        username: 'bob',
        roleCode: 'tenant_member',
        password: 'pw-123456',
        displayName: undefined,
      }),
    );
    await waitFor(() => expect(screen.getAllByText(/成员「bob」已添加/).length).toBeGreaterThan(0));
  });

  it('改角色触发 4701（最后一个租户管理员）时错误条可读呈现', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    const updateTenantMemberRole = vi
      .fn()
      .mockRejectedValue(orgError(4701, '不能移除最后一个租户管理员'));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: {
        listTenantMembers: vi.fn().mockResolvedValue(MEMBERS),
        listRoles: vi.fn().mockResolvedValue(ROLES),
        updateTenantMemberRole,
      },
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '改角色' })).toBeInTheDocument());
    // 偶发家族加固（记账第 6 例）：等 Table loading 遮罩退场（ant-spin-blur 期间 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getByRole('button', { name: '改角色' }));
    await pickSelectOption('角色', '租户成员');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => {
      // 错误条可读呈现（批5-1 antd Alert 断言面重写，按内容匹配）
      expect(screen.getAllByText(/不能移除最后一个租户管理员/).length).toBeGreaterThan(0);
    });
    expect(updateTenantMemberRole).toHaveBeenCalledWith('t-1', 'u-a', 'tenant_member');
  });

  it('无 member:manage 时操作入口不渲染（列表可读）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members'] }));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: { listTenantMembers: vi.fn().mockResolvedValue(MEMBERS), listRoles: vi.fn().mockResolvedValue(ROLES) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(screen.queryByText('添加成员')).not.toBeInTheDocument();
    expect(screen.queryByText('改角色')).not.toBeInTheDocument();
  });
});
