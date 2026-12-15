// 项目管理页测试（FE3）：团队强绑定 / 隔离口径 / CRUD / 归档软删 / 默认项目保护。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { ProjectsPage } from '@/pages/team/ProjectsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/teams/tm-1/projects']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
          <Route path="/teams/:teamId/projects" element={<ProjectsPage />} />
          <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const PROJECTS = [
  { id: 'pj-1', tenantId: 't-1', teamId: 'tm-1', name: '默认项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
  { id: 'pj-2', tenantId: 't-1', teamId: 'tm-1', name: '官网重构', description: '门户站点', createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
];

function baseClient(): Record<string, unknown> {
  return { listProjects: vi.fn().mockResolvedValue(PROJECTS) };
}

describe('ProjectsPage（FE3 · 团队强绑定）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
  });

  it('渲染列表：名称/归档 Tag/描述，查询 URL 携带当前 teamId（隔离口径）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['project:read', 'project:manage', 'menu:projects'] }));
    const listProjects = vi.fn().mockResolvedValue(PROJECTS);
    renderPage({ listProjects });
    await waitFor(() => expect(screen.getByText('默认项目')).toBeInTheDocument());
    expect(screen.getByText('官网重构')).toBeInTheDocument();
    expect(listProjects).toHaveBeenCalledWith('tm-1', { includeArchived: false });
  });

  it('无团队上下文：空态引导 + 不发请求（FE1 降级口径复用）', async () => {
    resetMe();
    const listProjects = vi.fn();
    renderPage({ listProjects });
    expect(await screen.findByText('选择租户与团队后查看')).toBeInTheDocument();
    expect(listProjects).not.toHaveBeenCalled();
  });

  it('含已归档开关：切换即以 include_archived=true 重拉', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['project:read', 'project:manage', 'menu:projects'] }));
    const listProjects = vi.fn().mockResolvedValue(PROJECTS);
    renderPage({ listProjects });
    await waitFor(() => expect(listProjects).toHaveBeenCalledWith('tm-1', { includeArchived: false }));
    await userEvent.click(screen.getByLabelText('含已归档'));
    await waitFor(() => expect(listProjects).toHaveBeenCalledWith('tm-1', { includeArchived: true }));
  });

  it('新建：提交 createProject（name + description 空省略）与当前 teamId', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['project:read', 'project:manage', 'menu:projects'] }));
    const createProject = vi.fn().mockResolvedValue(PROJECTS[1]);
    renderPage({ ...baseClient(), createProject });
    await waitFor(() => expect(screen.getAllByText('新建项目').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建项目')[0]!);
    await userEvent.type(screen.getByLabelText('项目名称'), '官网重构');
    await userEvent.type(screen.getByLabelText('描述'), '门户站点');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createProject).toHaveBeenCalledWith('tm-1', { name: '官网重构', description: '门户站点' }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('改名：默认项目保护 1001 文案透出（边界格 A）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['project:read', 'project:manage', 'menu:projects'] }));
    const updateProject = vi.fn().mockRejectedValue(new Error('默认项目不可改名'));
    renderPage({ ...baseClient(), updateProject });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '改名' }).length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByRole('button', { name: '改名' })[0]!);
    const renameInput = screen.getByLabelText('新名称') as HTMLInputElement;
    await userEvent.clear(renameInput);
    await userEvent.type(renameInput, '改名尝试');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(updateProject).toHaveBeenCalledWith('tm-1', 'pj-1', { name: '改名尝试' }));
    expect(await screen.findAllByText(/默认项目不可改名/)).not.toHaveLength(0);
  });

  it('删除流：ConfirmDialog 确认后调 archiveProject（QA-DEF-P2-10 删除+迁移语义），影响面计数+明细呈现', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['project:read', 'project:manage', 'menu:projects'] }));
    const archiveProject = vi.fn().mockResolvedValue({
      project: PROJECTS[1],
      movedSessions: [{ id: 'bs-1', title: '迁移会话甲', lastActiveAt: '2026-12-14T08:00:00Z' }],
    });
    const listProjectBoundSessions = vi.fn().mockResolvedValue([
      { id: 'bs-1', title: '迁移会话甲', lastActiveAt: '2026-12-14T08:00:00Z' },
    ]);
    renderPage({ ...baseClient(), archiveProject, listProjectBoundSessions });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // W-NEW-02：默认项目行删除钮禁用 + tooltip 说明（前端禁用态先于后端拦截）
    const delBtns = screen.getAllByRole('button', { name: '删除' });
    const disabledBtn = delBtns.find((b) => (b as HTMLButtonElement).disabled);
    expect(disabledBtn).toBeTruthy();
    expect(disabledBtn).toHaveAttribute('title', '默认项目不可删除');
    // 删除非默认行（官网重构）
    await userEvent.click(delBtns.find((b) => !(b as HTMLButtonElement).disabled) ?? delBtns[0]!);
    // QA-DEF-P2-10 影响面：计数 + 可展开明细 + 移入默认项目文案
    expect(await screen.findByText('该项目有 1 个会话')).toBeInTheDocument();
    expect(screen.getByText(/删除后这些会话将移入团队默认项目/)).toBeInTheDocument();
    await userEvent.click(screen.getByText(/查看绑定会话明细/));
    expect(screen.getByText('迁移会话甲')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(archiveProject).toHaveBeenCalledWith('tm-1', 'pj-2'));
    // 成功提示带影响数（服务端确认口径 movedSessions）
    expect(await screen.findAllByText(/1 个会话已移入团队默认项目/)).not.toHaveLength(0);
    expect(listProjectBoundSessions).toHaveBeenCalledWith('tm-1', 'pj-2');
  });
});
