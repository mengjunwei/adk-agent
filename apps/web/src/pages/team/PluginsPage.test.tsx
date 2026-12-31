// 插件管理页测试（W-NEW-13 批 1 管理面）：列表元数据面 / 来源五格式 tag /
// 无团队空态不发请求 / 过滤 AND 叠加 / 安装 FormData 上传流 / 启停 PATCH enabled /
// 卸载确认 / 无写码只读。门控口径：入口与列表门控对齐 skill:manage（后端五端点
// 全复用 SKILL_MANAGE——无独立 plugin 码）。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { PluginsPage } from '@/pages/team/PluginsPage';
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

/** 多团队夹具（归属列三档）：one-tenant=档②（单租户+多团队）/ two-tenants=档①（多租户+多团队） */
function makeTwoTeamsMe(shape: 'one-tenant' | 'two-tenants'): Me {
  const tenantBase = { roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] as string[] };
  const teamBase = { roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] };
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants:
      shape === 'one-tenant'
        ? [{ id: 't-1', name: '租户一', ...tenantBase }]
        : [
            { id: 't-1', name: '租户一', ...tenantBase },
            { id: 't-2', name: '租户二', ...tenantBase },
          ],
    teams:
      shape === 'one-tenant'
        ? [
            { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', ...teamBase },
            { id: 'tm-2', tenantId: 't-1', tenantName: '租户一', name: '团队二', ...teamBase },
          ]
        : [
            { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', ...teamBase },
            { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二', ...teamBase },
          ],
  };
}

const PERMS = ['skill:manage'];

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/capabilities']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/capabilities" element={<PluginsPage />} />
              <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const PLUGINS = [
  {
    id: 'pl-1',
    teamId: 'tm-1',
    name: 'review-expert',
    version: '1.2.0',
    displayName: '评审专家',
    description: '代码评审专家包（含技能与 MCP）',
    sourceFormat: 'claude',
    status: 1,
    ownerUserId: 'u-1',
    hasMcp: true,
    skillsCount: 2,
    mcpCount: 1,
    manifestDigest: 'aa'.repeat(32),
    installedAt: '2026-12-19T08:00:00Z',
    updatedAt: '2026-12-19T08:00:00Z',
  },
  {
    id: 'pl-2',
    teamId: 'tm-1',
    name: 'deploy-pack',
    version: '',
    displayName: '部署包',
    description: '',
    sourceFormat: 'codex',
    status: 0,
    ownerUserId: 'u-1',
    hasMcp: false,
    manifestDigest: 'bb'.repeat(32),
    installedAt: '2026-12-19T09:00:00Z',
    updatedAt: '2026-12-19T09:00:00Z',
  },
];

function makeClient(stubs: Record<string, unknown>) {
  return { ...stubs } as unknown as ApiClient;
}

describe('PluginsPage（插件管理 · W-NEW-13 批 1 管理面）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
  });

  it('渲染列表：displayName 主显+name mono 小字/来源 tag/状态 tag，数据走聚合端点 listAllPlugins', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listAllPlugins = vi.fn().mockResolvedValue(PLUGINS);
    renderPage(makeClient({ listAllPlugins }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    // 主列 displayName 优先 + name mono 小字辅助
    expect(screen.getByText('review-expert')).toBeInTheDocument();
    // 来源五格式中文标签
    expect(screen.getByText('Claude Code')).toBeInTheDocument();
    expect(screen.getByText('Codex')).toBeInTheDocument();
    // 状态 tag + 操作列启停钮同文本（tag 启用/停用 + pl-2 行钮「启用」）→ 计数版
    expect(screen.getAllByText('启用').length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText('停用').length).toBeGreaterThanOrEqual(2);
    expect(listAllPlugins).toHaveBeenCalledWith();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求（FE2 隔离口径）', async () => {
    resetMe();
    const listAllPlugins = vi.fn();
    renderPage(makeClient({ listAllPlugins }));
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('插件按所属团队聚合展示，加入团队后即可在此管理')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllPlugins).not.toHaveBeenCalled();
  });

  it('过滤：关键词+状态+来源 AND 叠加', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderPage(makeClient({ listAllPlugins: vi.fn().mockResolvedValue(PLUGINS) }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    // 关键词命中一个
    await userEvent.type(screen.getByPlaceholderText('搜索显示名、名称或描述…'), '评审');
    expect(screen.getByText('评审专家')).toBeInTheDocument();
    expect(screen.queryByText('部署包')).not.toBeInTheDocument();
    // 复位关键词，来源筛选 codex → 只剩部署包
    await userEvent.clear(screen.getByPlaceholderText('搜索显示名、名称或描述…'));
    const sourceSel = () =>
      document.querySelector('[aria-label="按来源筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(sourceSel());
    await userEvent.click(
      await screen.findByText('Codex', { selector: '.ant-select-item-option-content' }),
    );
    expect(screen.getByText('部署包')).toBeInTheDocument();
    expect(screen.queryByText('评审专家')).not.toBeInTheDocument();
    // 状态筛选启用 → 空（部署包是停用）
    const statusSel = () =>
      document.querySelector('[aria-label="按状态筛选"] .ant-select-selector') as HTMLElement;
    fireEvent.mouseDown(statusSel());
    await userEvent.click(
      await screen.findByText('启用', { selector: '.ant-select-item-option-content' }),
    );
    expect(screen.getByText('没有匹配的插件')).toBeInTheDocument();
  });

  it('安装流：选 zip 包+单团队默认预填选择器+覆盖勾选+成功摘要 toast 与自动刷新', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const uploadPlugin = vi.fn().mockResolvedValue({
      id: 'pl-new',
      name: 'new-pack',
      displayName: '新插件',
      version: '1.0.0',
      sourceFormat: 'claude',
      skillsCount: 3,
      mcpCount: 2,
      hasMcp: true,
      replaced: true,
    });
    const listAllPlugins = vi.fn().mockResolvedValue([]);
    renderPage(makeClient({ listAllPlugins, uploadPlugin }));
    await userEvent.click(screen.getAllByRole('button', { name: '安装插件' })[0]!);
    const file = new File([new Uint8Array([1, 2, 3])], 'plugin.zip', { type: 'application/zip' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    expect(input).not.toBeNull();
    Object.defineProperty(input, 'files', { value: [file] });
    fireEvent.change(input);
    await waitFor(() => expect(screen.getByText('plugin.zip')).toBeInTheDocument());
    // 单团队：团队选择器仍显示且默认预填当前团队 tm-1
    expect(screen.getAllByLabelText('所属团队').length).toBeGreaterThan(0);
    await userEvent.click(screen.getByRole('checkbox', { name: /覆盖安装/ }));
    await userEvent.click(screen.getByRole('button', { name: '上传' }));
    await waitFor(() => expect(uploadPlugin).toHaveBeenCalledTimes(1));
    const [tid, sent, opts] = uploadPlugin.mock.calls[0] as unknown as [
      string,
      File,
      { replace: boolean },
    ];
    expect(tid).toBe('tm-1');
    expect(sent.name).toBe('plugin.zip');
    expect(opts).toEqual({ replace: true });
    expect(await screen.findByText(/已安装 3 个技能、2 个 MCP/)).toBeInTheDocument();
    await waitFor(() => expect(listAllPlugins.mock.calls.length).toBeGreaterThanOrEqual(2));
  });

  it('启停：行「停用」钮 PATCH body {enabled:false}', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const setPluginStatus = vi.fn().mockResolvedValue({ status: 0 });
    renderPage(makeClient({ listAllPlugins: vi.fn().mockResolvedValue(PLUGINS), setPluginStatus }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    // 偶发家族收口（遮罩时序）：Table loading 退场比行钮入 DOM 晚一帧（Spin 反相只落 effect），等可点再点
    await clickWhenReady(() => screen.getByRole('button', { name: '停用' }));
    await waitFor(() => expect(setPluginStatus).toHaveBeenCalledWith('tm-1', 'pl-1', false));
  });

  it('卸载：确认弹窗后 DELETE', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const deletePlugin = vi.fn().mockResolvedValue(undefined);
    renderPage(makeClient({ listAllPlugins: vi.fn().mockResolvedValue(PLUGINS), deletePlugin }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    await clickWhenReady(() => screen.getAllByRole('button', { name: '卸载' })[0]!);
    expect(screen.getByText(/将硬删其携带技能、归属 MCP 与存储目录/)).toBeInTheDocument();
    await clickWhenReady(() => screen.getByRole('button', { name: '确认卸载' }));
    await waitFor(() => expect(deletePlugin).toHaveBeenCalledWith('tm-1', 'pl-1'));
  });

  it('无 skill:manage 码：操作列空 + 安装钮不在（只读形态）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['skill:read'] }));
    renderPage(makeClient({ listAllPlugins: vi.fn().mockResolvedValue(PLUGINS) }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '安装插件' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '卸载' })).not.toBeInTheDocument();
  });
});

describe('PluginsPage 归属列三档+行内 join（E 件二阶段）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
  });

  const row = (id: string, teamId: string, displayName: string) => ({
    id,
    teamId,
    name: 'review-expert',
    version: '1.0',
    displayName,
    description: '',
    sourceFormat: 'claude',
    status: 1,
    ownerUserId: 'u-1',
    hasMcp: false,
    manifestDigest: 'cc'.repeat(32),
    installedAt: '2026-12-19T08:00:00Z',
    updatedAt: '2026-12-19T08:00:00Z',
  });

  it('档① 多租户+多团队：租户列与所属团队列都在，租户列按行 teamId join 取名', async () => {
    await setupMe(makeTwoTeamsMe('two-tenants'));
    const listAllPlugins = vi.fn().mockResolvedValue([row('pl-1', 'tm-1', '评审专家')]);
    renderPage(makeClient({ listAllPlugins }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '所属团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    // join 断言：PluginDto 只带 teamId——经 me.teams 反查团队名/租户名
    expect(screen.getByText('团队一')).toBeInTheDocument();
    expect(screen.getByText('租户一')).toBeInTheDocument();
  });

  it('档② 单租户+多团队：所属团队列在、租户列隐', async () => {
    await setupMe(makeTwoTeamsMe('one-tenant'));
    const listAllPlugins = vi.fn().mockResolvedValue([row('pl-1', 'tm-1', '评审专家')]);
    renderPage(makeClient({ listAllPlugins }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '所属团队' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('档③ 单租户+单团队：所属团队列与租户列都隐', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listAllPlugins = vi.fn().mockResolvedValue([row('pl-1', 'tm-1', '评审专家')]);
    renderPage(makeClient({ listAllPlugins }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '所属团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('失真回归：聚合行 teamId 与首个团队不同时列显行内团队名，不串首团队名（FE-6：无 currentTeam 语境）', async () => {
    await setupMe(makeTwoTeamsMe('one-tenant'));
    // 聚合数据面返回跨团队行（tm-2 团队二）——列必须显行内「团队二」，不得回落首团队「团队一」
    const listAllPlugins = vi.fn().mockResolvedValue([row('pl-1', 'tm-2', '评审专家')]);
    renderPage(makeClient({ listAllPlugins }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.getByText('团队二')).toBeInTheDocument();
    expect(screen.queryByText('团队一')).not.toBeInTheDocument();
  });
});

describe('PluginsPage FE-6 写钮并集判码 + 行级写钮行内锚（不系 currentTeam）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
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

  it('首团队缺 skill:manage、次团队持码 → 安装钮渲染（并集）；行操作按行内团队码（tm-1 行隐、tm-2 行显）', async () => {
    await setupMe(twoTeamMe(['skill:read'], ['skill:read', 'skill:manage']));
    renderPage(
      makeClient({
        listAllPlugins: vi.fn().mockResolvedValue([
          { ...PLUGINS[0]!, id: 'pl-1', teamId: 'tm-1' },
          { ...PLUGINS[0]!, id: 'pl-2', teamId: 'tm-2', name: 'deploy-pack', displayName: '部署包' },
        ]),
      }),
    );
    await waitFor(() => expect(screen.getByText('部署包')).toBeInTheDocument());
    expect(screen.getAllByRole('button', { name: '安装插件' }).length).toBeGreaterThanOrEqual(1);
    // 仅 tm-2 行（持 skill:manage）出现操作列「详情/启停/卸载」
    expect(screen.getAllByRole('button', { name: '卸载' })).toHaveLength(1);
    expect(screen.getAllByRole('button', { name: '详情' })).toHaveLength(1);
  });

  it('两团队皆缺 skill:manage → 安装钮与行操作均不渲染（fail-closed 负例）', async () => {
    await setupMe(twoTeamMe(['skill:read'], ['skill:read']));
    renderPage(makeClient({ listAllPlugins: vi.fn().mockResolvedValue(PLUGINS) }));
    await waitFor(() => expect(screen.getByText('评审专家')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '安装插件' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '卸载' })).not.toBeInTheDocument();
  });
});
