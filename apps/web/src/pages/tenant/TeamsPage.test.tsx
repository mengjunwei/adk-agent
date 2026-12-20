// TeamsPage：列表渲染 + 创建 + 改名交互 + 权限门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TeamsPage } from '@/pages/tenant/TeamsPage';
import { makeMeFixture, makeMultiTenantMe, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/teams', route: '/tenants/t-1/teams' };

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TeamsPage', () => {
  it('W-NEW-08 含归档开关：缺省仅活跃（无参调用），勾选即带 include_archived=true 重拉并呈现归档行（恢复钮可达）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'team:manage'] }));
    const listTeams = vi.fn().mockResolvedValue([
      { id: 'tm-1', tenantId: 't-1', name: '团队一', archivedAt: null },
      { id: 'tm-2', tenantId: 't-1', name: '已归档队', archivedAt: '2026-12-15T00:00:00Z' },
    ]);
    renderPage(<TeamsPage />, { ...PARAMS, client: { listTeams } });
    // 缺省调用：无参（后端缺省仅活跃语义）
    await waitFor(() => expect(listTeams).toHaveBeenCalledWith('t-1', { includeArchived: false }));
    await waitFor(() => expect(screen.getByText('团队一')).toBeInTheDocument());
    // 归档行缺省不勾选时也渲染（mock 全量返回——真实链路由后端过滤；本例验开关参数与行渲染）
    expect(screen.getByLabelText('含已归档')).toBeInTheDocument();
    await userEvent.click(screen.getByLabelText('含已归档'));
    // 勾选即带 include_archived=true 重拉
    await waitFor(() => expect(listTeams).toHaveBeenCalledWith('t-1', { includeArchived: true }));
    expect(screen.getAllByText('已归档').length).toBeGreaterThan(0);
    // 归档行恢复钮可达（archivedAt != null → 恢复语义）
    expect(screen.getByRole('button', { name: '恢复' })).toBeInTheDocument();
  });


  it('渲染团队列表（名称/状态）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'team:manage'] }));
    renderPage(<TeamsPage />, {
      ...PARAMS,
      client: {
        listTeams: vi.fn().mockResolvedValue([
          { id: 'tm-1', tenantId: 't-1', name: '团队一', archivedAt: null },
          { id: 'tm-2', tenantId: 't-1', name: '旧团队', archivedAt: '2026-01-01T00:00:00Z' },
        ]),
      },
    });
    await waitFor(() => expect(screen.getByText('团队一')).toBeInTheDocument());
    expect(screen.getByText('旧团队')).toBeInTheDocument();
    expect(screen.getByText('已归档')).toBeInTheDocument();
    expect(screen.getByText('活跃')).toBeInTheDocument();
  });

  it('持 team:manage 时新建团队：提交调 createTeam 并刷新', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'team:manage'] }));
    const createTeam = vi.fn().mockResolvedValue({ id: 'tm-3', tenantId: 't-1', name: '新团队' });
    const listTeams = vi
      .fn()
      .mockResolvedValueOnce([{ id: 'tm-1', tenantId: 't-1', name: '团队一', archivedAt: null }])
      .mockResolvedValueOnce([
        { id: 'tm-1', tenantId: 't-1', name: '团队一', archivedAt: null },
        { id: 'tm-3', tenantId: 't-1', name: '新团队', archivedAt: null },
      ]);
    renderPage(<TeamsPage />, { ...PARAMS, client: { listTeams, createTeam } });
    await waitFor(() => expect(screen.getAllByText('新建团队').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建团队')[0]!);
    await userEvent.type(screen.getByLabelText('团队名称'), '新团队');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createTeam).toHaveBeenCalledWith('t-1', '新团队'));
    await waitFor(() => expect(screen.getByText('新团队')).toBeInTheDocument());
  });

  it('持 team:manage 时改名：提交调 updateTeam', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'team:manage'] }));
    const updateTeam = vi.fn().mockResolvedValue(undefined);
    const listTeams = vi.fn().mockResolvedValue([{ id: 'tm-1', tenantId: 't-1', name: '团队一', archivedAt: null }]);
    renderPage(<TeamsPage />, { ...PARAMS, client: { listTeams, updateTeam } });
    await waitFor(() => expect(screen.getByRole('button', { name: '改名' })).toBeInTheDocument());
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getByRole('button', { name: '改名' }));
    const input = screen.getByLabelText('新名称');
    await userEvent.clear(input);
    await userEvent.type(input, '改名团队');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(updateTeam).toHaveBeenCalledWith('t-1', 'tm-1', { name: '改名团队' }));
  });

  it('无 team:manage 时新建/改名入口不渲染', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams'] }));
    renderPage(<TeamsPage />, {
      ...PARAMS,
      client: { listTeams: vi.fn().mockResolvedValue([{ id: 'tm-1', tenantId: 't-1', name: '团队一' }]) },
    });
    await waitFor(() => expect(screen.getByText('团队一')).toBeInTheDocument());
    expect(screen.queryByText('新建团队')).not.toBeInTheDocument();
    expect(screen.queryByText('改名')).not.toBeInTheDocument();
  });
});
describe('TeamsPage 租户列三档（E 件定域页归宿显式化）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  it('multiTenant 显租户列且 join 取名（行 TeamDto.tenantId）', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['menu:teams', 'team:manage'] }));
    renderPage(<TeamsPage />, { ...PARAMS, client: { listTeams: vi.fn().mockResolvedValue([
      { id: 'team-1', tenantId: 't-1', name: '团队甲', createdAt: '2026-12-19T08:00:00Z', archivedAt: null },
    ]) } });
    await waitFor(() => expect(screen.getByText('团队甲')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('租户一')).toBeInTheDocument();
  });

  it('单租户：租户列隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'team:manage'] }));
    renderPage(<TeamsPage />, { ...PARAMS, client: { listTeams: vi.fn().mockResolvedValue([
      { id: 'team-1', tenantId: 't-1', name: '团队甲', createdAt: '2026-12-19T08:00:00Z', archivedAt: null },
    ]) } });
    await waitFor(() => expect(screen.getByText('团队甲')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });
});
