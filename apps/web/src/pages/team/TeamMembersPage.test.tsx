// TeamMembersPage：列表 + 添加（本租户成员）+ 改角色 + 4705 保护可读 + 门控（A1 Task 5.2）。
import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TeamMembersPage } from '@/pages/team/TeamMembersPage';
import { makeMeFixture, makeMultiTenantMe, orgError, pickSelectOption, renderPage, resetMe, setupMe, type Me } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/members', route: '/members?teamId=tm-1' };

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

  it('添加成员（W-NEW-11 目录搜索）：关键词防抖拉全平台用户，选中提交 addTeamMember', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    const addTeamMember = vi.fn().mockResolvedValue(undefined);
    const listDirectoryUsers = vi
      .fn()
      .mockResolvedValue([{ id: 'u-b', username: 'bob', displayName: '鲍勃' }]);
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: {
        listTeamMembers: vi.fn().mockResolvedValue([]),
        listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)),
        listDirectoryUsers,
        addTeamMember,
      },
    });
    await waitFor(() => expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('添加成员')[0]!);
    // 远程搜索模式：初始无候选，关键词输入防抖 300ms 后拉目录
    expect(await screen.findByText(/输入关键词搜索全平台用户/)).toBeInTheDocument();
    const searchBox = screen.getByPlaceholderText('搜索成员…') as HTMLInputElement;
    await userEvent.type(searchBox, 'bob');
    await waitFor(
      () => expect(listDirectoryUsers).toHaveBeenCalledWith('t-1', { q: 'bob', limit: 20 }),
      { timeout: 3000 },
    );
    // 目录结果灌入候选（exclude=本团队成员响应式过滤）
    await waitFor(() => expect(screen.getByRole('button', { name: /鲍勃/ })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: /鲍勃/ }));
    fireEvent.mouseDown(screen.getByLabelText('团队角色').closest('.ant-select-selector')!);
    expect(await screen.findByText('团队管理员', { selector: '.ant-select-item-option-content' })).toBeInTheDocument();
    await pickSelectOption('团队角色', '团队成员');
    await userEvent.click(screen.getByRole('button', { name: '添加' }));
    await waitFor(() => expect(addTeamMember).toHaveBeenCalledWith('tm-1', { userId: 'u-b', roleId: 'r-2' }));
  });

  it('添加非租户成员被拒 4705：错误条可读呈现（目录模式仍可构造——服务端一步化语义保护闸保留）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    const addTeamMember = vi.fn().mockRejectedValue(orgError(4705, '成员必须先属于该租户'));
    renderPage(<TeamMembersPage />, {
      ...PARAMS,
      client: {
        listTeamMembers: vi.fn().mockResolvedValue([]),
        listTeamRoles: vi.fn().mockResolvedValue(ROLES.filter((r) => r.scope === 2)),
        // W-NEW-11 目录模式：候选=目录搜索结果（全局新账号）——4705 服务端一步化保护闸保留（服务端拒时透出）
        listDirectoryUsers: vi.fn().mockResolvedValue([{ id: 'u-b', username: 'bob', displayName: '鲍勃' }]),
        addTeamMember,
      },
    });
    await waitFor(() => expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('添加成员')[0]!);
    const searchBox = screen.getByPlaceholderText('搜索成员…') as HTMLInputElement;
    await userEvent.type(searchBox, 'bob');
    await waitFor(() => expect(screen.getByRole('button', { name: /鲍勃/ })).toBeInTheDocument(), { timeout: 3000 });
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
describe('TeamMembersPage 租户列三档（E 件定域页归宿显式化）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  const member = { userId: 'u-2', username: 'bob', displayName: '小波', roleId: 'r-1', roleCode: 'team_member', roleName: '团队成员', joinedAt: '2026-12-19T08:00:00Z' };

  it('multiTenant 显租户列（行同租户取页面级租户名）', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    renderPage(<TeamMembersPage />, { ...PARAMS, client: {
      listTeamMembers: vi.fn().mockResolvedValue([member]),
      listTeamRoles: vi.fn().mockResolvedValue([]),
    } });
    await waitFor(() => expect(screen.getByText('小波')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('租户一')).toBeInTheDocument();
  });

  it('单租户：租户列隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['member:manage'], teamPerms: ['menu:team_members', 'team:manage_members'] }));
    renderPage(<TeamMembersPage />, { ...PARAMS, client: {
      listTeamMembers: vi.fn().mockResolvedValue([member]),
      listTeamRoles: vi.fn().mockResolvedValue([]),
    } });
    await waitFor(() => expect(screen.getByText('小波')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });
});

describe('TeamMembersPage FE-5/FE-6 平路径显式选团队 + 写钮锚所选团队', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  /** 双团队夹具：首团队/次团队权限集可分离（显式选团队语境锚形状）。 */
  function twoTeamMe(first: string[], second: string[]): Me {
    const base = makeMeFixture({ teamPerms: first });
    return {
      ...base,
      teams: [
        { ...base.teams[0]!, perms: [...first] },
        { ...base.teams[0]!, id: 'tm-2', name: '团队二', perms: [...second] },
      ],
    };
  }

  it('缺省回落首个持 menu:team_members 码团队（tm-1 无码 → tm-2）；多团队渲染页内选择器', async () => {
    await setupMe(twoTeamMe(['skill:read'], ['menu:team_members', 'team:manage_members']));
    const listTeamMembers = vi.fn().mockResolvedValue([]);
    renderPage(<TeamMembersPage />, {
      path: '/members',
      route: '/members',
      client: { listTeamMembers, listTeamRoles: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(listTeamMembers).toHaveBeenCalledWith('tm-2'));
    expect(screen.getAllByLabelText('选择团队').length).toBeGreaterThan(0);
    expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0);
  });

  it('?teamId= 指定无 team:manage_members 的团队 → 写钮隐藏（写码锚所选团队，非并集）', async () => {
    await setupMe(twoTeamMe(['menu:team_members', 'team:manage_members'], ['menu:team_members']));
    const listTeamMembers = vi.fn().mockResolvedValue(MEMBERS);
    renderPage(<TeamMembersPage />, {
      path: '/members',
      route: '/members?teamId=tm-2',
      client: { listTeamMembers, listTeamRoles: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(listTeamMembers).toHaveBeenCalledWith('tm-2');
    expect(screen.queryByText('添加成员')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '改角色' })).not.toBeInTheDocument();
  });

  it('?teamId= 指定持码团队 → 写钮渲染（正例）', async () => {
    await setupMe(twoTeamMe(['menu:team_members'], ['menu:team_members', 'team:manage_members']));
    const listTeamMembers = vi.fn().mockResolvedValue(MEMBERS);
    renderPage(<TeamMembersPage />, {
      path: '/members',
      route: '/members?teamId=tm-2',
      client: { listTeamMembers, listTeamRoles: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(screen.getByText('爱丽丝')).toBeInTheDocument());
    expect(listTeamMembers).toHaveBeenCalledWith('tm-2');
    expect(screen.getAllByText('添加成员').length).toBeGreaterThan(0);
    expect(screen.getAllByRole('button', { name: '改角色' }).length).toBeGreaterThan(0);
  });

  it('多团队选择器切换团队：写入 ?teamId= 并拉对应团队数据', async () => {
    await setupMe(twoTeamMe(['menu:team_members', 'team:manage_members'], ['menu:team_members']));
    const listTeamMembers = vi.fn().mockResolvedValue([]);
    renderPage(<TeamMembersPage />, {
      path: '/members',
      route: '/members',
      client: { listTeamMembers, listTeamRoles: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(listTeamMembers).toHaveBeenCalledWith('tm-1'));
    const teamSel = screen
      .getAllByLabelText('选择团队')
      .map((el) => el.closest('.ant-select-selector'))
      .find((el): el is Element => el != null);
    expect(teamSel).toBeDefined();
    fireEvent.mouseDown(teamSel!);
    const opt = await screen.findByText('团队二', { selector: '.ant-select-item-option-content' });
    fireEvent.click(opt.closest('.ant-select-item-option') ?? opt);
    await waitFor(() => expect(listTeamMembers).toHaveBeenCalledWith('tm-2'));
    // 切到无码团队后写钮随所选团队隐藏
    await waitFor(() => expect(screen.queryByText('添加成员')).not.toBeInTheDocument());
  });
});
