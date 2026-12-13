// RolesPage：列表 + 创建（权限码勾选）+ 内置只读 + 删除 4703 保护 + 门控（A1 Task 5.2）。
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RolesPage } from '@/pages/tenant/RolesPage';
import { makeMeFixture, orgError, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/roles', route: '/tenants/t-1/roles' };

const ROLES = [
  {
    id: 'r-builtin',
    code: 'tenant_admin',
    name: '租户管理员',
    scope: 1,
    builtin: true,
    menuPerms: ['menu:teams'],
    resourcePerms: ['role:manage'],
  },
  {
    id: 'r-custom',
    code: 'reviewer',
    name: '评审员',
    scope: 1,
    builtin: false,
    menuPerms: ['menu:teams'],
    resourcePerms: [],
  },
];

const TREE = [
  { code: 'menu:tenants', parentId: null, kind: 1, scope: 'platform' },
  { code: 'menu:teams', parentId: null, kind: 1, scope: 'tenant' },
  { code: 'menu:roles', parentId: null, kind: 1, scope: 'tenant' },
  { code: 'menu:sessions', parentId: null, kind: 1, scope: 'team' },
  { code: 'role:manage', parentId: null, kind: 2, scope: 'tenant' },
  { code: 'team:manage', parentId: null, kind: 2, scope: 'tenant' },
  { code: 'session:create', parentId: null, kind: 2, scope: 'team' },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('RolesPage', () => {
  it('渲染角色列表：内置角色标记只读，自定义角色可编辑删除', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue(ROLES), getPermTree: vi.fn().mockResolvedValue(TREE) },
    });
    await waitFor(() => expect(screen.getByText('租户管理员')).toBeInTheDocument());
    expect(screen.getByText('内置')).toBeInTheDocument();
    expect(screen.getByText('评审员')).toBeInTheDocument();
    // 内置行「只读」，无编辑/删除；自定义行有（FE1b IconBtn：aria-label 查询）
    expect(screen.getByText('只读')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '编辑' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '删除' })).toBeInTheDocument();
  });

  it('新建角色：权限树勾选（团队级角色不显示租户码）+ 提交 createRole 全量契约', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    const createRole = vi.fn().mockResolvedValue(ROLES[1]);
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue([]), getPermTree: vi.fn().mockResolvedValue(TREE), createRole },
    });
    await waitFor(() => expect(screen.getAllByText('新建角色').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建角色')[0]!);
    await userEvent.type(screen.getByLabelText('角色代码'), 'reviewer');
    // 默认租户级：分区齐备（租户+团队），勾租户菜单码 menu:teams（PermCheckTree 分组树）
    expect(screen.getByText('租户权限 · 菜单权限')).toBeInTheDocument();
    expect(screen.getByText('团队权限 · 菜单权限')).toBeInTheDocument();
    const menuBox = screen.getByLabelText(/menu:teams/) as HTMLInputElement;
    await userEvent.click(menuBox);
    expect(menuBox.checked).toBe(true);
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createRole).toHaveBeenCalledTimes(1));
    expect(createRole).toHaveBeenCalledWith('t-1', {
      code: 'reviewer',
      name: 'reviewer',
      scope: 1,
      perms: ['menu:teams'],
    });
  });

  it('切团队级后租户码从勾选列表消失（role_may_hold 前端过滤）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue([]), getPermTree: vi.fn().mockResolvedValue(TREE) },
    });
    await waitFor(() => expect(screen.getAllByText('新建角色').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建角色')[0]!);
    await userEvent.selectOptions(screen.getByLabelText('级别'), '2');
    // FE1b PermCheckTree（scope→kind 分组树）：切团队级后租户分区整体消失，仅团队分区在
    expect(screen.queryByText('租户权限 · 菜单权限')).toBeNull();
    const teamMenuField = screen.getByText('团队权限 · 菜单权限').closest('label')?.parentElement as HTMLElement;
    expect(within(teamMenuField).getByLabelText(/menu:sessions/)).toBeTruthy();
    expect(within(teamMenuField).queryByLabelText(/menu:teams/)).toBeNull();
  });

  it('删除被引用角色 4703 错误条可读呈现', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    const deleteRole = vi.fn().mockRejectedValue(orgError(4703, '角色仍被成员引用，不可删除'));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: {
        listRoles: vi.fn().mockResolvedValue(ROLES),
        getPermTree: vi.fn().mockResolvedValue(TREE),
        deleteRole,
      },
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '删除' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() =>
      expect(screen.getByTestId('toast-error')).toHaveTextContent('角色仍被成员引用，不可删除'),
    );
    expect(deleteRole).toHaveBeenCalledWith('t-1', 'r-custom');
  });

  it('无 role:manage 时新建入口不渲染', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles'] }));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue(ROLES), getPermTree: vi.fn().mockResolvedValue(TREE) },
    });
    await waitFor(() => expect(screen.getByText('租户管理员')).toBeInTheDocument());
    expect(screen.queryByText('新建角色')).not.toBeInTheDocument();
  });
});
