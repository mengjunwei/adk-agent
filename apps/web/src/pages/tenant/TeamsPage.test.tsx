// TeamsPage：列表渲染 + 创建 + 改名交互 + 权限门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TeamsPage } from '@/pages/tenant/TeamsPage';
import { makeMeFixture, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/teams', route: '/tenants/t-1/teams' };

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TeamsPage', () => {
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
