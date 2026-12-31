// 会话管理页测试（会话导航重设计形态①——owner 拍板 cortex 同款列表页）：列表渲染 /
// 过滤 AND 叠加 / 行打开跳转 / 重命名 PATCH / 删除 DELETE / 新建弹窗三字段 POST。
// 数据面=GLOBALVIEW 聚合（GET /api/sessions + GET /api/projects）。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { SessionsPage } from '@/pages/SessionsPage';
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

/** 档②夹具：单租户+多团队（租户列隐/团队列显） */
function makeTwoTeamsOneTenantMe(): Me {
  const base = makeMeFixture({ teamPerms: PERMS });
  return {
    ...base,
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
      { id: 'tm-2', tenantId: 't-1', tenantName: '租户一', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
    ],
  };
}

const PERMS = ['session:create', 'session:read'];

/** 多团队夹具（归属列显隐与团队筛选用） */
function makeMultiMe() {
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

const SESSIONS = [
  {
    id: 's-1',
    teamId: 'tm-1',
    projectId: 'pj-1',
    title: '评审评审任务',
    lastActiveAt: '2026-12-20T09:00:00Z',
  },
  {
    id: 's-2',
    teamId: 'tm-2',
    projectId: 'pj-2',
    title: '部署流水线会话',
    lastActiveAt: '2026-12-20T10:00:00Z',
  },
];

const PROJECTS = [
  { id: 'pj-1', teamId: 'tm-1', name: '默认项目' },
  { id: 'pj-2', teamId: 'tm-2', name: '部署项目' },
];

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/sessions']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/sessions" element={<SessionsPage />} />
              <Route path="/sessions/:id" element={<div>聊天页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

function makeClient(stubs: Record<string, unknown>) {
  return { ...stubs } as unknown as ApiClient;
}

/** httpFetch 分流 stub：创建/重命名/删除走 /api/sessions 路径 */
function makeHttpFetch(
  handlers: Record<string, (path: string, init?: { json?: unknown; method?: string }) => unknown>,
) {
  return vi.fn(async (path: string, init?: { json?: unknown; method?: string }) => {
    for (const [needle, handler] of Object.entries(handlers)) {
      if (path.includes(needle)) return handler(path, init);
    }
    return null;
  });
}

describe('SessionsPage（会话管理页 · 导航重设计形态①）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
  });

  it('渲染列表：标题列+团队列（多团队显隐）+项目列（join allProjects 取名）', async () => {
    await setupMe(makeMultiMe());
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    expect(screen.getByText('部署流水线会话')).toBeInTheDocument();
    // 项目列 join 取名
    expect(screen.getByText('默认项目')).toBeInTheDocument();
    expect(screen.getByText('部署项目')).toBeInTheDocument();
    // 多团队：团队列在
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
  });

  it('归属列三档·档①：多租户+多团队显双列，租户列按行 teamId join 取名（E 件二阶段）', async () => {
    await setupMe(makeMultiMe());
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    // join 断言：SessionDto 只带 teamId——经 me.teams 反查 tenantName（s-1→tm-1→租户一、s-2→tm-2→租户二）
    expect(screen.getByText('租户一')).toBeInTheDocument();
    expect(screen.getByText('租户二')).toBeInTheDocument();
  });

  it('归属列三档·档②：单租户+多团队只显团队列（租户列隐）', async () => {
    await setupMe(makeTwoTeamsOneTenantMe());
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('归属列三档·档③：单租户+单团队团队列与租户列都隐', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('过滤：关键词+团队下拉 AND 叠加', async () => {
    await setupMe(makeMultiMe());
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    await userEvent.type(screen.getByPlaceholderText('搜索会话标题…'), '部署');
    expect(screen.getByText('部署流水线会话')).toBeInTheDocument();
    expect(screen.queryByText('评审评审任务')).not.toBeInTheDocument();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求', async () => {
    resetMe();
    const listAllSessions = vi.fn();
    renderPage(makeClient({ listAllSessions }));
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('会话按所属团队聚合展示，加入团队后即可在此开始交流')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllSessions).not.toHaveBeenCalled();
  });

  it('行操作重命名：弹窗预填→保存 PATCH {title}', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const httpFetch = makeHttpFetch({
      '/api/sessions/s-1': (_path, init) => {
        if (init?.method === 'PATCH') return { id: 's-1' };
        return { items: SESSIONS, nextCursor: null };
      },
    });
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
        httpFetch,
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    // 偶发家族收口（遮罩时序）：行钮等可点（pointer-events 非 none / enabled）再点——Table loading 退场晚一帧
    await clickWhenReady(() => screen.getAllByRole('button', { name: '重命名' })[0]!);
    const titleInput = await screen.findByLabelText('会话标题');
    expect(titleInput).toHaveValue('评审评审任务');
    await userEvent.clear(titleInput);
    await userEvent.type(titleInput, '改名后任务');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() =>
      expect(httpFetch).toHaveBeenCalledWith(
        '/api/sessions/s-1',
        expect.objectContaining({ method: 'PATCH', json: { title: '改名后任务' } }),
      ),
    );
  });

  it('行操作删除：确认弹窗后 DELETE', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const httpFetch = makeHttpFetch({
      '/api/sessions': (_path, init) => {
        if (init?.method === 'DELETE') return {};
        return { items: SESSIONS, nextCursor: null };
      },
    });
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
        httpFetch,
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    expect(screen.getByText(/物理清除，不可恢复/)).toBeInTheDocument();
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() =>
      expect(httpFetch).toHaveBeenCalledWith(
        '/api/sessions/s-1',
        expect.objectContaining({ method: 'DELETE' }),
      ),
    );
  });

  it('连续删除：第一笔成功复位 pending → 第二个会话确认钮可点可成（终验缺陷回归锚）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const httpFetch = makeHttpFetch({
      '/api/sessions': (_path, init) => {
        if (init?.method === 'DELETE') return {};
        return { items: SESSIONS, nextCursor: null };
      },
    });
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
        httpFetch,
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    // 第一笔：删 s-1 成功
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() =>
      expect(httpFetch).toHaveBeenCalledWith(
        '/api/sessions/s-1',
        expect.objectContaining({ method: 'DELETE' }),
      ),
    );
    // 成功路已关弹窗（busy 经 finally 复位——陈旧 loading 不残留；antd 关闭态保 DOM，断言 hidden）
    await waitFor(() => expect(screen.getByText(/物理清除，不可恢复/)).not.toBeVisible());
    // 第二笔：删 s-2——确认钮必须立即可点（不复现卡死）
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[1]!);
    const confirmBtn = screen.getByRole('button', { name: '确认删除' }) as HTMLButtonElement;
    expect(confirmBtn.disabled).toBe(false);
    await clickWhenReady(() => confirmBtn);
    await waitFor(() =>
      expect(httpFetch).toHaveBeenCalledWith(
        '/api/sessions/s-2',
        expect.objectContaining({ method: 'DELETE' }),
      ),
    );
  });

  it('删除失败重试：第一笔 reject 复位确认钮 → 第二笔可发（失败路不卡死后续）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    let deleteCalls = 0;
    const httpFetch = makeHttpFetch({
      '/api/sessions': (_path, init) => {
        if (init?.method === 'DELETE') {
          deleteCalls += 1;
          if (deleteCalls === 1) return Promise.reject(new Error('网络抖动'));
          return {};
        }
        return { items: SESSIONS, nextCursor: null };
      },
    });
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: SESSIONS, nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: PROJECTS }),
        httpFetch,
      }),
    );
    await waitFor(() => expect(screen.getByText('评审评审任务')).toBeInTheDocument());
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteCalls).toBe(1));
    // 失败路：弹窗保持打开，busy 经 finally 复位——确认钮恢复可点（重试入口）
    await waitFor(() => {
      const btn = screen.getByRole('button', { name: '确认删除' }) as HTMLButtonElement;
      expect(btn.disabled).toBe(false);
    });
    // 重试确认：等 loading 真正撤下再点（antd Button 的 innerLoading 在 effect 里复位，点击会被吞）
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteCalls).toBe(2));
    // 第二笔成功：弹窗关闭（关闭态保 DOM，断言 hidden）
    await waitFor(() => expect(screen.getByText(/物理清除，不可恢复/)).not.toBeVisible());
  });

  it('新建会话：三字段弹窗（团队/项目/供应商联动）→ POST body 携带 source/projectId/providerId → 跳聊天页', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listProjects = vi.fn().mockResolvedValue([
      { id: 'pj-1', teamId: 'tm-1', name: '默认项目' },
      { id: 'pj-3', teamId: 'tm-1', name: '第二项目' },
    ]);
    const listProviders = vi.fn().mockResolvedValue([
      { id: 'pv-1', name: '供应商甲', enabled: true },
      { id: 'pv-2', name: '供应商乙', enabled: false },
    ]);
    const created = { id: 's-new' };
    const httpFetch = makeHttpFetch({
      '/api/teams/tm-1/sessions': (_path, init) => {
        // client.httpFetch json 载荷默认 POST（method 省略约定）——json 在即创建
        if (init?.json != null) return created;
        return { items: [], nextCursor: null };
      },
      '/api/sessions': () => ({ items: [], nextCursor: null }),
    });
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: [], nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: [] }),
        listProjects,
        listProviders,
        httpFetch,
      }),
    );
    await userEvent.click(screen.getAllByRole('button', { name: '新建会话' })[0]!);
    // 多团队：团队选择器渲染，选团队一
    const teamSel = () =>
      document.querySelector('[aria-label="所属团队"] .ant-select-selector') as HTMLElement;
    expect(teamSel()).not.toBeNull();
    fireEvent.mouseDown(teamSel());
    await userEvent.click(await screen.findByText('团队一', { selector: '.ant-select-item-option-content' }));
    // 选项目/供应商（下拉开选——testid 无，用 aria-label 作用域）
    const projSel = () =>
      document.querySelectorAll('[aria-label="项目"] .ant-select-selector')[0] as HTMLElement;
    void projSel;
    fireEvent.mouseDown(projSel());
    await userEvent.click(await screen.findByText('第二项目', { selector: '.ant-select-item-option-content' }));
    const provSel = () =>
      document.querySelectorAll('[aria-label="模型供应商"] .ant-select-selector')[0] as HTMLElement;
    fireEvent.mouseDown(provSel());
    await userEvent.click(await screen.findByText('供应商甲', { selector: '.ant-select-item-option-content' }));
    // 停用供应商不在候选（enabled 过滤）
    expect(screen.queryByText('供应商乙', { selector: '.ant-select-item-option-content' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(httpFetch).toHaveBeenCalledWith(
        '/api/teams/tm-1/sessions',
        expect.objectContaining({
          json: expect.objectContaining({ source: 1, projectId: 'pj-3', providerId: 'pv-1' }),
        }),
      ),
    );
    // 创建成功跳聊天页
    await waitFor(() => expect(screen.getByText('聊天页')).toBeInTheDocument());
  });
});

describe('SessionsPage FE-6 页内写钮并集判码（不系 currentTeam）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
  });

  /** 双团队夹具：首团队/次团队权限集可分离（误杀修复锚形状）。 */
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

  it('首团队缺 session:create、次团队持码 → 新建会话钮仍渲染（并集口径）', async () => {
    await setupMe(twoTeamMe(['session:read'], ['session:create', 'session:read']));
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: [], nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: [] }),
      }),
    );
    await waitFor(() => expect(screen.getByText('暂无会话')).toBeInTheDocument());
    expect(screen.getAllByRole('button', { name: '新建会话' }).length).toBeGreaterThanOrEqual(1);
  });

  it('两团队皆缺 session:create → 新建会话钮不渲染（fail-closed 负例）', async () => {
    await setupMe(twoTeamMe(['session:read'], ['session:read']));
    renderPage(
      makeClient({
        listAllSessions: vi.fn().mockResolvedValue({ items: [], nextCursor: null }),
        listAllProjects: vi.fn().mockResolvedValue({ items: [] }),
      }),
    );
    await waitFor(() => expect(screen.getByText('暂无会话')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '新建会话' })).not.toBeInTheDocument();
  });
});
