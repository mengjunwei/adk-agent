// Skill 管理页测试（FE2 →GLOBALVIEW 二期聚合 →中文名称批）：聚合数据面 /
// 归属列数据驱动显隐 / 显示名主列+slug 小字辅助 / 新建显式选团队+记忆上次 /
// 行级写码 / 同名跨团队聚合并存 / 交互流。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { SkillsPage } from '@/pages/team/SkillsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import {
  clickWhenReady,
  makeMeFixture,
  resetMe,
  setupMe,
  type Me,
} from '@/test/tenantTeamTestHarness';

const PERMS = ['skill:read', 'skill:manage'];

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/capabilities']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/capabilities" element={<SkillsPage />} />
              <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const SKILLS = [
  { id: 'sk-1', teamId: 'tm-1', slug: 'review-helper', displayName: '评审助手', version: '1.0', description: '评审助手', tags: ['review'], allowedTools: [], triggerOnly: false, builtin: false, enabled: true, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
  { id: 'sk-2', teamId: 'tm-1', slug: 'deploy-notes', displayName: '部署文档', version: null, description: '部署文档生成', tags: [], allowedTools: [], triggerOnly: true, builtin: false, enabled: false, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
];

// 同名跨团队夹具（GLOBALVIEW 二期聚合并存）：A/B 各有同名 deploy，行内 teamId 区分
const SKILLS_MULTI = [
  { id: 'sk-a', teamId: 'tm-1', slug: 'deploy', displayName: '部署流水线', version: 'v1', description: '部署流水线', tags: [], allowedTools: [], triggerOnly: false, builtin: false, enabled: true, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
  { id: 'sk-b', teamId: 'tm-2', slug: 'deploy', displayName: '部署流水线', version: 'v2', description: '部署流水线', tags: [], allowedTools: [], triggerOnly: false, builtin: false, enabled: true, createdAt: '2026-12-14T09:00:00Z', updatedAt: '2026-12-14T09:00:00Z' },
];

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

describe('SkillsPage（GLOBALVIEW 二期 · 聚合面 →中文名称批）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.removeItem('adk.lastResourceTeamId');
  });

  it('渲染列表：显示名主列+slug 小字辅助/启停 Tag，数据走聚合端点 listAllSkills', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listAllSkills = vi.fn().mockResolvedValue(SKILLS);
    renderPage({ listAllSkills });
    await waitFor(() => expect(screen.getByText('部署文档')).toBeInTheDocument());
    // 主列 displayName 与描述列「评审助手」同文——getAllByText 双命中即两列各一
    expect(screen.getAllByText('评审助手').length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText('review-helper')).toBeInTheDocument();
    expect(screen.getByText('deploy-notes')).toBeInTheDocument();
    expect(screen.getByText('启用')).toBeInTheDocument();
    expect(screen.getByText('已停用')).toBeInTheDocument();
    expect(listAllSkills).toHaveBeenCalledWith();
    // 单团队：不渲染归属列
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('批5-4 筛选升级：状态+标签+关键词 AND 叠加（FilterBar）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderPage({ listAllSkills: vi.fn().mockResolvedValue(SKILLS) });
    await waitFor(() => expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(2));
    // aria-label 双命中（外层 div+内部 input）→ 一律 testid 作用域 + fireEvent.mouseDown 开下拉
    const statusSel = () => document.querySelector('[aria-label="按状态筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(statusSel());
    await userEvent.click(await screen.findByText('停用', { selector: '.ant-select-item-option-content' }));
    expect(screen.queryByText(/评审助手/)).toBeNull();
    expect(screen.getByText('部署文档')).toBeInTheDocument();
    // 状态复位全部：两行都在
    fireEvent.mouseDown(statusSel());
    await userEvent.click(await screen.findByText('全部状态', { selector: '.ant-select-item-option-content' }));
    expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(2);
    // 标签多选 review：只剩评审助手（部署文档无标签被排）
    const tagSel = () => document.querySelector('[aria-label="按标签筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(tagSel());
    await userEvent.click(await screen.findByText('review', { selector: '.ant-select-item-option-content' }));
    expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(1);
    expect(screen.queryByText('部署文档')).toBeNull();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求', async () => {
    resetMe();
    const listAllSkills = vi.fn();
    renderPage({ listAllSkills });
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('Skill 按所属团队聚合展示，加入团队后即可在此管理')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllSkills).not.toHaveBeenCalled();
  });

  it('归属列数据驱动显隐：多团队显团队列、多租户显租户列（行内 join 取名）', async () => {
    await setupMe(makeMultiMe());
    const listAllSkills = vi.fn().mockResolvedValue(SKILLS_MULTI);
    renderPage({ listAllSkills });
    await waitFor(() => expect(screen.getByText('团队二')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('租户二')).toBeInTheDocument();
  });

  it('同名跨团队聚合并存（存储 (team_id,slug) 唯一天然隔离）：两行并列 + 归属列区分', async () => {
    await setupMe(makeMultiMe());
    const listAllSkills = vi.fn().mockResolvedValue(SKILLS_MULTI);
    renderPage({ listAllSkills });
    await waitFor(() => expect(screen.getByText('v1')).toBeInTheDocument());
    expect(screen.getByText('v2')).toBeInTheDocument();
  });

  it('新建（单团队）：提交 createSkill（显示名必填+slug+content）与行内所属团队', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const createSkill = vi.fn().mockResolvedValue({ id: 'sk-new' });
    renderPage({
      listAllSkills: vi.fn().mockResolvedValue([]),
      createSkill,
    });
    await waitFor(() => expect(screen.getAllByText('新建 Skill').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建 Skill')[0]!);
    // 单团队零负担：团队 Form.Item 隐藏（input 在 DOM 但表单项带 hidden 类）
    expect(screen.getByLabelText('所属团队').closest('.ant-form-item')).toHaveClass('ant-form-item-hidden');
    await userEvent.type(screen.getByLabelText('显示名'), '评审助手新');
    await userEvent.type(screen.getByLabelText('slug'), 'review-helper-new');
    await userEvent.type(screen.getByLabelText('内容（.md 全文）'), '---\nname: review-helper-new\n---\n正文');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createSkill).toHaveBeenCalledWith('tm-1', {
        slug: 'review-helper-new',
        displayName: '评审助手新',
        content: expect.stringContaining('正文'),
      }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
    // 记忆上次创建团队（共享键）
    expect(localStorage.getItem('adk.lastResourceTeamId')).toBe('tm-1');
  });

  it('新建（多团队）：显式选目标团队并记忆上次（reopen 预选）', async () => {
    await setupMe(makeMultiMe());
    const createSkill = vi.fn().mockResolvedValue({ id: 'sk-new' });
    renderPage({
      listAllSkills: vi.fn().mockResolvedValue(SKILLS_MULTI),
      createSkill,
    });
    await waitFor(() => expect(screen.getAllByText('新建 Skill').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建 Skill')[0]!);
    // 初始预选当前团队（团队一）——selection-item 作用域
    expect(screen.getByText('租户一 / 团队一', { selector: '.ant-select-selection-item' })).toBeInTheDocument();
    fireEvent.mouseDown(screen.getByLabelText('所属团队').closest('.ant-select-selector')!);
    const opt = await screen.findByText('租户二 / 团队二', { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
    fireEvent.click(opt.closest('.ant-select-item-option') ?? opt);
    await userEvent.type(screen.getByLabelText('显示名'), '新技能');
    await userEvent.type(screen.getByLabelText('slug'), 'fresh-skill');
    await userEvent.type(screen.getByLabelText('内容（.md 全文）'), '正文');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createSkill).toHaveBeenCalledWith('tm-2', {
        slug: 'fresh-skill',
        displayName: '新技能',
        content: expect.stringContaining('正文'),
      }),
    );
    expect(localStorage.getItem('adk.lastResourceTeamId')).toBe('tm-2');
  });

  it('启停切换：updateSkill 传反相 enabled（teamId 取行内）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const updateSkill = vi.fn().mockResolvedValue(undefined);
    renderPage({
      listAllSkills: vi.fn().mockResolvedValue(SKILLS),
      updateSkill,
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '停用' })).toBeInTheDocument());
    // 批5-2 加固（DevOps b51 偶发同族：Table loading 期 pointer-events:none 拒点）
    await waitFor(() => expect(screen.getByRole('button', { name: '停用' })).toBeEnabled());
    // 偶发家族收口（遮罩时序）：toBeEnabled 不看 pointer-events——遮罩退场晚一帧，须按祖先链等可点
    await clickWhenReady(() => screen.getByRole('button', { name: '停用' }));
    await waitFor(() => expect(updateSkill).toHaveBeenCalledWith('tm-1', 'sk-1', { enabled: false }));
  });

  it('删除流：确认后调 deleteSkill，失败 toast 透出（teamId 取行内）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const deleteSkill = vi.fn().mockRejectedValue(new Error('内置 Skill 不可删除'));
    renderPage({
      listAllSkills: vi.fn().mockResolvedValue(SKILLS),
      deleteSkill,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '删除' })[0]!);
    // 批5-2 加固（DevOps b51 偶发记账）：等确认钮退出 loading/禁用态再点（Table loading 竞态防护）
    await waitFor(() => expect(screen.getByRole('button', { name: '确认删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteSkill).toHaveBeenCalledWith('tm-1', 'sk-1'));
    expect(await screen.findAllByText(/内置 Skill 不可删除/)).not.toHaveLength(0);
  });
});

  it('P3 编辑 UI：查看弹窗编辑钮→表单预填→保存 PATCH displayName+content（slug 不入 patch）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    const getSkillContent = vi.fn().mockResolvedValue({ content: '---\nname: review-helper\n---\n\n正文' });
    const updateSkill = vi.fn().mockResolvedValue(undefined);
    renderPage({ listAllSkills: vi.fn().mockResolvedValue(SKILLS), getSkillContent, updateSkill });
    await waitFor(() => expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(1));
    // 行点击开查看弹窗
    await clickWhenReady(() => screen.getAllByText(/评审助手/)[0]!);
    await waitFor(() => expect(screen.getByTestId('skill-content-view')).toBeInTheDocument());
    // 查看态编辑钮 → 编辑态表单预填
    await userEvent.click(screen.getByTestId('skill-edit-btn'));
    const nameInput = await screen.findByLabelText('显示名');
    expect(nameInput).toHaveValue('评审助手');
    // slug 只读展示（Form.Item 无 name 不注入 id——按值断言；disabled 不可改）
    const slugInput = screen.getByDisplayValue('review-helper') as HTMLInputElement;
    expect(slugInput).toBeDisabled();
    await userEvent.clear(nameInput);
    await userEvent.type(nameInput, '评审助手改');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() =>
      expect(updateSkill).toHaveBeenCalledWith('tm-1', 'sk-1', {
        displayName: '评审助手改',
        content: expect.stringContaining('正文'),
      }),
    );
    // patch 无 slug 键（slug 不可改——后端结构忽略双保险）
    const patch = updateSkill.mock.calls[0]?.[2] as Record<string, unknown>;
    expect('slug' in patch).toBe(false);
  });

describe('SkillsPage FE-6 写钮并集判码 + 行级/弹窗写钮行内锚（不系 currentTeam）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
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

  it('首团队缺 skill:manage、次团队持码 → 页头两写钮渲染（并集）；tm-1 行操作与查看弹窗编辑钮按行内码隐藏', async () => {
    await setupMe(twoTeamMe(['skill:read'], ['skill:read', 'skill:manage']));
    const getSkillContent = vi.fn().mockResolvedValue({ content: '---\nname: review-helper\n---\n\n正文' });
    renderPage({ listAllSkills: vi.fn().mockResolvedValue(SKILLS), getSkillContent });
    await waitFor(() => expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(1));
    expect(screen.getAllByRole('button', { name: '上传压缩包' }).length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByRole('button', { name: '新建 Skill' }).length).toBeGreaterThanOrEqual(1);
    // 行级写钮锚行内团队（tm-1 无 skill:manage → 行操作不渲染）
    expect(screen.queryByRole('button', { name: '删除' })).not.toBeInTheDocument();
    // 查看弹窗编辑钮同锚行内团队
    await clickWhenReady(() => screen.getAllByText(/评审助手/)[0]!);
    await waitFor(() => expect(screen.getByTestId('skill-content-view')).toBeInTheDocument());
    expect(screen.queryByTestId('skill-edit-btn')).not.toBeInTheDocument();
  });

  it('两团队皆缺 skill:manage → 页头写钮不渲染（fail-closed 负例）', async () => {
    await setupMe(twoTeamMe(['skill:read'], ['skill:read']));
    renderPage({ listAllSkills: vi.fn().mockResolvedValue(SKILLS) });
    await waitFor(() => expect(screen.getAllByText(/评审助手/).length).toBeGreaterThanOrEqual(1));
    expect(screen.queryByRole('button', { name: '上传压缩包' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '新建 Skill' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '删除' })).not.toBeInTheDocument();
  });
});
