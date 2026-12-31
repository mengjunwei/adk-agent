// 项目管理页测试（FE3 → GLOBALVIEW 一期）：聚合数据面 / 归属列数据驱动显隐 /
// 新建显式选团队+记忆上次 / CRUD / 硬删删除 / 默认项目保护。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { ProjectsPage } from '@/pages/team/ProjectsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import { makeMeFixture, pickSelectOption, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import type { Me } from '@/test/tenantTeamTestHarness';

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/projects']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/projects" element={<ProjectsPage />} />
              <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const PROJECTS = [
  { id: 'pj-1', tenantId: 't-1', teamId: 'tm-1', name: '默认项目', description: null, createdBy: 'u-1', createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
  { id: 'pj-2', tenantId: 't-1', teamId: 'tm-1', name: '官网重构', description: '门户站点', createdBy: 'u-1', createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
];

// 跨团队聚合面：pj-3 属团队二/租户二（归属列断言用）
const PROJECTS_MULTI = [
  ...PROJECTS,
  { id: 'pj-3', tenantId: 't-2', teamId: 'tm-2', name: '数据平台', description: null, createdBy: 'u-1', createdAt: '2026-12-14T09:00:00Z', updatedAt: '2026-12-14T09:00:00Z' },
];

function page(items: typeof PROJECTS) {
  return { items, next_cursor: null };
}

function baseClient(): Record<string, unknown> {
  return { listAllProjects: vi.fn().mockResolvedValue(page(PROJECTS)) };
}

const PERMS = ['project:read', 'project:manage', 'menu:projects'];

/** 多团队/多租户 fixture（归属列与团队选择用） */
function makeMultiMe(): Me {
  const base = makeMeFixture({ teamPerms: PERMS });
  return {
    ...base,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
      { id: 't-2', name: '租户二', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
    ],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
      { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
    ],
  };
}

describe('ProjectsPage（GLOBALVIEW 一期 · 聚合面）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.removeItem('adk.lastProjectTeamId');
  });

  it('渲染列表：名称/描述，数据走聚合端点 listAllProjects', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listAllProjects = vi.fn().mockResolvedValue(page(PROJECTS));
    renderPage({ listAllProjects });
    await waitFor(() => expect(screen.getByText('默认项目')).toBeInTheDocument());
    expect(screen.getByText('官网重构')).toBeInTheDocument();
    expect(listAllProjects).toHaveBeenCalledWith();
    // 单团队：不渲染归属列
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求', async () => {
    resetMe();
    const listAllProjects = vi.fn();
    renderPage({ listAllProjects });
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('项目按所属团队聚合展示，加入团队后即可在此管理')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllProjects).not.toHaveBeenCalled();
  });

  it('归属列数据驱动显隐：多团队显团队列、多租户显租户列（行内 join 名称）', async () => {
    await setupMe(makeMultiMe());
    const listAllProjects = vi.fn().mockResolvedValue(page(PROJECTS_MULTI));
    renderPage({ listAllProjects });
    await waitFor(() => expect(screen.getByText('数据平台')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('团队二')).toBeInTheDocument();
    expect(screen.getByText('租户二')).toBeInTheDocument();
  });

  it('新建（单团队）：提交 createProject（name + description 空省略）与行内所属团队', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const createProject = vi.fn().mockResolvedValue(PROJECTS[1]);
    renderPage({ ...baseClient(), createProject });
    await waitFor(() => expect(screen.getAllByText('新建项目').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建项目')[0]!);
    // 单团队零负担：团队 Form.Item 隐藏（input 在 DOM 但表单项带 hidden 类）
    expect(screen.getByLabelText('所属团队').closest('.ant-form-item')).toHaveClass('ant-form-item-hidden');
    await userEvent.type(screen.getByLabelText('项目名称'), '官网重构');
    await userEvent.type(screen.getByLabelText('描述'), '门户站点');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createProject).toHaveBeenCalledWith('tm-1', { name: '官网重构', description: '门户站点' }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('新建（多团队）：显式选目标团队并记忆上次（reopen 预选）', async () => {
    await setupMe(makeMultiMe());
    const createProject = vi.fn().mockResolvedValue(PROJECTS_MULTI[2]);
    renderPage({
      listAllProjects: vi.fn().mockResolvedValue(page(PROJECTS_MULTI)),
      createProject,
    });
    await waitFor(() => expect(screen.getAllByText('新建项目').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建项目')[0]!);
    // 初始预选当前团队（团队一）——多租户标签带「租户 / 团队」前缀，selection-item 作用域
    expect(screen.getByText('租户一 / 团队一', { selector: '.ant-select-selection-item' })).toBeInTheDocument();
    await pickSelectOption('所属团队', '租户二 / 团队二');
    await userEvent.type(screen.getByLabelText('项目名称'), '数据平台');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createProject).toHaveBeenCalledWith('tm-2', { name: '数据平台' }));
    // 记忆上次选择
    expect(localStorage.getItem('adk.lastProjectTeamId')).toBe('tm-2');
    // reopen：destroyOnHidden 重挂载 → initialValue 从记忆恢复
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await userEvent.click(screen.getAllByText('新建项目')[0]!);
    expect(
      await screen.findByText('租户二 / 团队二', { selector: '.ant-select-selection-item' }, { timeout: 3000 }),
    ).toBeInTheDocument();
  });

  it('改名：默认项目保护 1001 文案透出（边界格 A，teamId 取行内）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const updateProject = vi.fn().mockRejectedValue(new Error('默认项目不可改名'));
    renderPage({ ...baseClient(), updateProject });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '改名' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '改名' })[0]!);
    const renameInput = screen.getByLabelText('新名称') as HTMLInputElement;
    await userEvent.clear(renameInput);
    await userEvent.type(renameInput, '改名尝试');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(updateProject).toHaveBeenCalledWith('tm-1', 'pj-1', { name: '改名尝试' }));
    expect(await screen.findAllByText(/默认项目不可改名/)).not.toHaveLength(0);
  });

  it('删除流：确认后调 deleteProject（QA-DEF-P2-10 硬删+迁移语义），影响面计数+明细呈现（teamId 取行内）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const deleteProject = vi.fn().mockResolvedValue({ movedSessions: 1 });
    const listProjectBoundSessions = vi.fn().mockResolvedValue([
      { id: 'bs-1', title: '迁移会话甲', lastActiveAt: '2026-12-14T08:00:00Z' },
    ]);
    renderPage({ ...baseClient(), deleteProject, listProjectBoundSessions });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // W-NEW-02：默认项目行删除钮禁用 + tooltip 说明（前端禁用态先于后端拦截）
    const delBtns = screen.getAllByRole('button', { name: '删除' });
    const disabledBtn = delBtns.find((b) => (b as HTMLButtonElement).disabled);
    expect(disabledBtn).toBeTruthy();
    expect(disabledBtn).toHaveAttribute('title', '默认项目不可删除');
    // 偶发家族加固（记账第 5 例）：等 Table loading 遮罩退场（ant-spin-blur 期间 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    // 删除非默认行（官网重构）
    await userEvent.click(delBtns.find((b) => !(b as HTMLButtonElement).disabled) ?? delBtns[0]!);
    // QA-DEF-P2-10 影响面：计数 + 可展开明细 + 移入默认项目文案
    expect(await screen.findByText('该项目有 1 个会话')).toBeInTheDocument();
    expect(screen.getByText(/删除后这些会话将移入团队默认项目/)).toBeInTheDocument();
    await userEvent.click(screen.getByText(/查看绑定会话明细/));
    expect(screen.getByText('迁移会话甲')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteProject).toHaveBeenCalledWith('tm-1', 'pj-2'));
    // 成功提示带影响数（服务端确认口径 movedSessions）
    expect(await screen.findAllByText(/1 个绑定会话已移至团队默认项目/)).not.toHaveLength(0);
    expect(listProjectBoundSessions).toHaveBeenCalledWith('tm-1', 'pj-2');
  });
});

describe('ProjectsPage FE-6 写钮并集判码 + 行级码行内锚（不系 currentTeam）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.removeItem('adk.lastProjectTeamId');
  });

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

  it('首团队缺 project:manage、次团队持码 → 页头新建钮渲染；行级写钮按行内团队码（tm-1 行隐、tm-2 行显）', async () => {
    await setupMe(
      twoTeamMe(['project:read', 'menu:projects'], ['project:read', 'project:manage', 'menu:projects']),
    );
    renderPage({ listAllProjects: vi.fn().mockResolvedValue(page(PROJECTS_MULTI)) });
    await waitFor(() => expect(screen.getByText('数据平台')).toBeInTheDocument());
    expect(screen.getAllByRole('button', { name: '新建项目' }).length).toBeGreaterThanOrEqual(1);
    // 仅 tm-2 行（持 project:manage）出现行级写钮
    expect(screen.getAllByRole('button', { name: '改名' })).toHaveLength(1);
  });

  it('两团队皆缺 project:manage → 页头新建钮与行级写钮均不渲染（fail-closed 负例）', async () => {
    await setupMe(twoTeamMe(['project:read', 'menu:projects'], ['project:read', 'menu:projects']));
    renderPage({ listAllProjects: vi.fn().mockResolvedValue(page(PROJECTS_MULTI)) });
    await waitFor(() => expect(screen.getByText('数据平台')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '新建项目' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '改名' })).not.toBeInTheDocument();
  });
});
