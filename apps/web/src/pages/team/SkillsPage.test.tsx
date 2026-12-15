// Skill 管理页测试（FE2）：团队强绑定 / 隔离口径 / 降级 / 交互流。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { SkillsPage } from '@/pages/team/SkillsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import { makeMeFixture, resetMe, setupMe, type Me } from '@/test/tenantTeamTestHarness';

/** 同名夹具（TC-FE2-03/04）：团队 A/B 各建同名 deploy，版本不同——互斥可见的核心证据面。 */
function meForTeam(teamId: string, name: string): Me {
  const base = makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] });
  return {
    ...base,
    tenants: [{ ...base.tenants[0]!, id: 't-1', name: '租户一' }],
    teams: [{ ...base.teams[0]!, id: teamId, name }],
  };
}

/** 按团队返回同名不同版本（部署 v1/v2）——隔离口径的运行期证据。 */
function skillsForTeam(teamId: string) {
  return [
    {
      id: `sk-${teamId}`,
      slug: 'deploy',
      version: teamId === 'tm-1' ? 'v1' : 'v2',
      description: '部署流水线',
      tags: [],
      allowedTools: [],
      triggerOnly: false,
      builtin: false,
      enabled: true,
      createdAt: '2026-12-14T08:00:00Z',
      updatedAt: '2026-12-14T08:00:00Z',
    },
  ];
}

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/teams/tm-1/skills']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
          <Route path="/teams/:teamId/skills" element={<SkillsPage />} />
          <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const SKILLS = [
  { id: 'sk-1', slug: 'review-helper', version: '1.0', description: '评审助手', tags: ['review'], allowedTools: [], triggerOnly: false, builtin: false, enabled: true, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
  { id: 'sk-2', slug: 'deploy-notes', version: null, description: '部署文档生成', tags: [], allowedTools: [], triggerOnly: true, builtin: false, enabled: false, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
];

describe('SkillsPage（FE2 · 团队强绑定）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
  });

  it('渲染列表：slug/版本/启停 Tag 化，查询 URL 携带当前 teamId（隔离口径）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    const listSkills = vi.fn().mockResolvedValue(SKILLS);
    renderPage({ listSkills });
    await waitFor(() => expect(screen.getByText('review-helper')).toBeInTheDocument());
    expect(screen.getByText('deploy-notes')).toBeInTheDocument();
    expect(screen.getByText('启用')).toBeInTheDocument();
    expect(screen.getByText('已停用')).toBeInTheDocument();
    expect(listSkills).toHaveBeenCalledWith('tm-1');
  });

  it('批5-4 筛选升级：状态+标签+关键词 AND 叠加（FilterBar）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    renderPage({ listSkills: vi.fn().mockResolvedValue(SKILLS) });
    await waitFor(() => expect(screen.getByText('review-helper')).toBeInTheDocument());
    // aria-label 双命中（外层 div+内部 input）→ 一律 testid 作用域 + fireEvent.mouseDown 开下拉
    const statusSel = () => document.querySelector('[aria-label="按状态筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(statusSel());
    await userEvent.click(await screen.findByText('停用', { selector: '.ant-select-item-option-content' }));
    expect(screen.queryByText('review-helper')).toBeNull();
    expect(screen.getByText('deploy-notes')).toBeInTheDocument();
    // 状态复位全部：两行都在
    fireEvent.mouseDown(statusSel());
    await userEvent.click(await screen.findByText('全部状态', { selector: '.ant-select-item-option-content' }));
    expect(screen.getByText('review-helper')).toBeInTheDocument();
    // 标签多选 review：只剩 review-helper（deploy-notes 无标签被排）
    const tagSel = () => document.querySelector('[aria-label="按标签筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(tagSel());
    await userEvent.click(await screen.findByText('review', { selector: '.ant-select-item-option-content' }));
    expect(screen.getByText('review-helper')).toBeInTheDocument();
    expect(screen.queryByText('deploy-notes')).toBeNull();
  });

  it('无团队上下文：空态引导 + 不发请求（FE1 降级口径复用）', async () => {
    resetMe();
    const listSkills = vi.fn();
    renderPage({ listSkills });
    expect(await screen.findByText('选择租户与团队后查看')).toBeInTheDocument();
    expect(listSkills).not.toHaveBeenCalled();
  });

  it('新建：提交 createSkill 带 slug/content 与当前 teamId', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    const createSkill = vi.fn().mockResolvedValue({ id: 'sk-new' });
    renderPage({
      listSkills: vi.fn().mockResolvedValue([]),
      createSkill,
    });
    await waitFor(() => expect(screen.getAllByText('新建 Skill').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建 Skill')[0]!);
    await userEvent.type(screen.getByLabelText('slug'), 'review-helper');
    await userEvent.type(screen.getByLabelText('内容（.md 全文）'), '---\nname: review-helper\n---\n正文');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createSkill).toHaveBeenCalledWith('tm-1', { slug: 'review-helper', content: expect.stringContaining('正文') }));
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('启停切换：updateSkill 传反相 enabled', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    const updateSkill = vi.fn().mockResolvedValue(undefined);
    renderPage({
      listSkills: vi.fn().mockResolvedValue(SKILLS),
      updateSkill,
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '停用' })).toBeInTheDocument());
    // 批5-2 加固（DevOps b51 偶发同族：Table loading 期 pointer-events:none 拒点）
    await waitFor(() => expect(screen.getByRole('button', { name: '停用' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '停用' }));
    await waitFor(() => expect(updateSkill).toHaveBeenCalledWith('tm-1', 'sk-1', { enabled: false }));
  });

  it('同名跨团队互斥可见 + 切团队数据源切换（TC-FE2-03/04）：A/B 各建 deploy，切 B 后仅见 v2', async () => {
    await setupMe(meForTeam('tm-1', '团队一'));
    const listSkills = vi.fn((teamId: string) => Promise.resolve(skillsForTeam(teamId)));
    const view = renderPage({ listSkills });
    // 团队 A：同名 deploy 仅见 v1
    await waitFor(() => expect(listSkills).toHaveBeenCalledWith('tm-1'));
    expect(await screen.findByText('v1')).toBeInTheDocument();
    expect(screen.queryByText('v2')).toBeNull();
    // 切团队 B：currentTeam 变更 → teamId 重锚 → 重拉 tm-2，仅见 v2（无 A 残留行）
    await setupMe(meForTeam('tm-2', '团队二'));
    await waitFor(() => expect(listSkills).toHaveBeenCalledWith('tm-2'));
    expect(await screen.findByText('v2')).toBeInTheDocument();
    expect(screen.queryByText('v1')).toBeNull();
    view.unmount();
  });

  it('删除流：ConfirmDialog 确认后调 deleteSkill，失败 toast 透出', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read', 'skill:manage'] }));
    const deleteSkill = vi.fn().mockRejectedValue(new Error('内置 Skill 不可删除'));
    renderPage({
      listSkills: vi.fn().mockResolvedValue(SKILLS),
      deleteSkill,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByRole('button', { name: '删除' })[0]!);
    // 批5-2 加固（DevOps b51 偶发记账）：等确认钮退出 loading/禁用态再点（Table loading 竞态防护）
    await waitFor(() => expect(screen.getByRole('button', { name: '确认删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteSkill).toHaveBeenCalledWith('tm-1', 'sk-1'));
    expect(await screen.findAllByText(/内置 Skill 不可删除/)).not.toHaveLength(0);
  });
});
