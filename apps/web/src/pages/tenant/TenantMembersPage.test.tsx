// TenantMembersPage（RBAC 精简派生视图）：只读并集列表 + 来源团队标注 +
// 写操作退役（无添加/改角色/移除）+ 交互面指引团队页。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TenantMembersPage } from '@/pages/tenant/TenantMembersPage';
import { makeMeFixture, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/members', route: '/tenants/t-1/members' };

// 派生视图夹具：一人多团队=多行（alice 兼职团队二），行内来源团队/角色标注
const MEMBERS = [
  { userId: 'u-a', username: 'alice', displayName: '爱丽丝', teamId: 'tm-1', teamName: '默认团队', roleCode: 'team_admin', roleName: '团队管理员', joinedAt: '2026-01-01T00:00:00Z' },
  { userId: 'u-a', username: 'alice', displayName: '爱丽丝', teamId: 'tm-2', teamName: '二队', roleCode: 'team_member', roleName: '团队成员', joinedAt: '2026-01-02T00:00:00Z' },
  { userId: 'u-b', username: 'bob', displayName: '鲍勃', teamId: 'tm-1', teamName: '默认团队', roleCode: 'team_member', roleName: '团队成员', joinedAt: '2026-01-03T00:00:00Z' },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TenantMembersPage（RBAC 派生视图 · 只读）', () => {
  it('渲染派生列表：成员/用户名/来源团队/角色（一人多团队多行）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: { listTenantMembers: vi.fn().mockResolvedValue(MEMBERS) },
    });
    await waitFor(() => expect(screen.getAllByText('爱丽丝').length).toBe(2));
    expect(screen.getAllByText('alice')).toHaveLength(2);
    expect(screen.getByText('鲍勃')).toBeInTheDocument();
    // 来源团队标注（核心新增列）
    expect(screen.getAllByText('默认团队')).toHaveLength(2);
    expect(screen.getByText('二队')).toBeInTheDocument();
    // 团队内角色
    expect(screen.getByText('团队管理员')).toBeInTheDocument();
    // 一人多团队：alice 两行（rowKey 唯一性——不炸即结构通过）
    expect(screen.getAllByText('爱丽丝')).toHaveLength(2);
  });

  it('只读视图：无添加/改角色/移除操作面', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: { listTenantMembers: vi.fn().mockResolvedValue(MEMBERS) },
    });
    await waitFor(() => expect(screen.getAllByText('爱丽丝').length).toBeGreaterThan(0));
    // 写操作全部退役（RBAC 精简：增删改统一归团队页）
    expect(screen.queryByText('添加成员')).toBeNull();
    expect(screen.queryByRole('button', { name: '改角色' })).toBeNull();
    expect(screen.queryByRole('button', { name: '移除' })).toBeNull();
    expect(screen.queryByRole('columnheader', { name: '操作' })).toBeNull();
    // 交互指引（Toolbar 右侧说明）
    expect(screen.getByText(/成员增删改在团队页进行/)).toBeInTheDocument();
  });

  it('筛选：关键词命中成员/用户名/团队', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:tenant_members', 'member:manage'] }));
    renderPage(<TenantMembersPage />, {
      ...PARAMS,
      client: { listTenantMembers: vi.fn().mockResolvedValue(MEMBERS) },
    });
    await waitFor(() => expect(screen.getAllByText('爱丽丝').length).toBeGreaterThan(0));
    const input = screen.getByPlaceholderText('搜索成员、用户名、团队或角色…') as HTMLInputElement;
    await userEvent.type(input, '二队');
    expect(screen.getByText('二队')).toBeInTheDocument();
    expect(screen.queryByText('鲍勃')).toBeNull();
  });
});
