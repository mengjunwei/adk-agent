// RolesPage：列表 + 创建（权限码勾选）+ 内置只读 + 删除 4703 保护 + 门控（A1 Task 5.2）。
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RolesPage } from '@/pages/tenant/RolesPage';
import { makeMeFixture, makeMultiTenantMe, orgError, pickSelectOption, renderPage, resetMe, resetFeedback, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/roles', route: '/tenants/t-1/roles' };

// fixture 故意倒置（自定义在前内置在后）——断言渲染时内置角色置顶（cortex 模式 4）
const ROLES = [
  {
    id: 'r-custom',
    code: 'reviewer',
    name: '评审员',
    scope: 1,
    builtin: false,
    menuPerms: ['menu:teams'],
    resourcePerms: [],
  },
  {
    id: 'r-builtin',
    code: 'tenant_admin',
    name: '租户管理员',
    scope: 1,
    builtin: true,
    menuPerms: ['menu:teams'],
    resourcePerms: ['role:manage'],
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
  beforeEach(() => {
    resetFeedback();
  });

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
    await pickSelectOption('级别', '团队级');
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
    // 批5-2 加固：等钮可点再点（Table loading 期 pointer-events:none 拒点——b51/b52a 偶发同族）
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await waitFor(() => expect(screen.getByRole('button', { name: '删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await waitFor(() => expect(screen.getByRole('button', { name: '确认删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() =>
      expect(screen.getAllByText(/角色仍被成员引用，不可删除/).length).toBeGreaterThan(0),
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

  it('内置角色置顶：fixture 倒置（custom 先）渲染后内置行在前', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue(ROLES), getPermTree: vi.fn().mockResolvedValue(TREE) },
    });
    await waitFor(() => expect(screen.getByText('租户管理员')).toBeInTheDocument());
    const rows = screen.getAllByRole('row');
    // rows[0] 表头；数据行首行应为内置角色（tenant_admin），第二行 custom
    const bodyTexts = rows.slice(1).map((r) => r.textContent ?? '');
    expect(bodyTexts[0]).toContain('租户管理员');
    expect(bodyTexts[1]).toContain('评审员');
  });

  it('内置行「复制为新角色」：预填显示名（副本）/级别/权限集，代码留空必填', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: {
        listRoles: vi.fn().mockResolvedValue(ROLES),
        getPermTree: vi.fn().mockResolvedValue(TREE),
        createRole: vi.fn().mockResolvedValue(ROLES[0]),
      },
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '复制为新角色' }).length).toBeGreaterThan(0));
    // 偶发家族收编（第 8 点位补漏）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '复制为新角色' })[0]!);
    // 创建弹窗打开且预填：名称=原名（副本）、代码空、scope 保持 1
    expect(screen.getByLabelText('角色代码')).toHaveValue('');
    expect(screen.getByLabelText('显示名')).toHaveValue('租户管理员（副本）');
    // FE1b PermCheckTree 口径：复制预填的权限集在「租户权限 · 菜单权限」分区可见（menu:teams 勾选态继承）
    const menuField = screen.getByText('租户权限 · 菜单权限').closest('label')?.parentElement as HTMLElement;
    expect((within(menuField).getByLabelText(/menu:teams/) as HTMLInputElement).checked).toBe(true);
    // 修改代码后提交：带预填的权限集调用 createRole
    await userEvent.type(screen.getByLabelText('角色代码'), 'reviewer2');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(screen.getAllByText(/角色已创建/).length).toBeGreaterThan(0));
    // 提交成功后弹窗关闭（表单随卸载清空）
    // antd Modal 关闭走退场动画（jsdom 异步卸载）——缺席式等待
    await waitFor(() => expect(screen.queryByLabelText('显示名')).not.toBeInTheDocument());
  });

  it('W-NEW-09 预校验：code 含非法字符前端拦截不发请求（与后端 400 语义同源）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:roles', 'role:manage'] }));
    const createRole = vi.fn().mockResolvedValue({ id: 'r-new' });
    renderPage(<RolesPage />, {
      ...PARAMS,
      client: { listRoles: vi.fn().mockResolvedValue([]), getPermTree: vi.fn().mockResolvedValue([]), createRole },
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '新建角色' }).length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByRole('button', { name: '新建角色' })[0]!);
    await userEvent.type(screen.getByLabelText('角色代码'), 'dup-test-2');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    // pattern 校验拦截：无请求 + 字段级错误提示 + toast 提醒（W-NEW-14 静默观感收口）
    expect(await screen.findByText(/只能由小写字母、数字、下划线组成/)).toBeInTheDocument();
    expect(await screen.findByText('表单校验未通过，请检查标红字段')).toBeInTheDocument();
    expect(createRole).not.toHaveBeenCalled();
  });
});
describe('RolesPage 团队锚列三档（E 件归属标注③）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  const role = (id: string, name: string, teamId: string | null) => ({
    id,
    code: id,
    name,
    scope: 2,
    teamId,
    builtin: false,
    menuPerms: [],
    resourcePerms: [],
  });

  const clientOf = (rows: ReturnType<typeof role>[]) => ({
    listRoles: vi.fn().mockResolvedValue(rows),
    getPermTree: vi.fn().mockResolvedValue([]),
  });

  it('档① 多租户+多团队：团队锚列在——NULL 显「全域」、锚定行 join 取名', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['menu:teams', 'role:manage'] }));
    renderPage(<RolesPage />, { path: '/tenants/:tenantId/roles', route: '/tenants/t-1/roles', client: clientOf([role('r-1', '全域运维', null), role('r-2', '锚定角色', 'tm-2')]) });
    await waitFor(() => expect(screen.getByText('全域运维')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByText('全域')).toBeInTheDocument();
    expect(screen.getByText('团队二')).toBeInTheDocument();
  });

  it('档③ 单租户+单团队：团队锚列隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'role:manage'] }));
    renderPage(<RolesPage />, { path: '/tenants/:tenantId/roles', route: '/tenants/t-1/roles', client: clientOf([role('r-1', '全域运维', null)]) });
    await waitFor(() => expect(screen.getByText('全域运维')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByText('全域')).not.toBeInTheDocument();
  });
});
