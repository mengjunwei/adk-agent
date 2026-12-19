import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Outlet, Route, Routes } from 'react-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { AppSidebar } from '@/components/AppSidebar';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { ConfigProvider } from 'antd';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import type { Me } from '@/test/tenantTeamTestHarness';

const PROJECTS_FIXTURE = [
  {
    id: 'pj-default',
    tenantId: 't-1',
    teamId: 'tm-1',
    name: '默认项目',
    description: null,
    createdBy: 'u-1',
    archivedAt: null,
    createdAt: '2026-12-14T08:00:00Z',
    updatedAt: '2026-12-14T08:00:00Z',
  },
];

// FE3/批4b：新建会话供应商必选（方案 A）——启用供应商 fixture（openCreate 直建分支数据源）
const PROVIDERS_FIXTURE = [
  { id: 'pv-1', name: '本地 cc 代理', protocol: 1, baseUrl: 'http://127.0.0.1:15721', keySuffix: 'c9d0', enabled: true, myRelation: 'owner', ownerUserId: 'u-1', visibility: 1 },
];

/** GLOBALVIEW 跨团队 fixture：两租户两团队（归属/两级分组/跨团队创建用） */
function makeMultiMe(): Me {
  const base = makeMeFixture({ teamPerms: ['session:create'] });
  return {
    ...base,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
      { id: 't-2', name: '租户二', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
    ],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: ['session:create'] },
      { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: ['session:create'] },
    ],
  };
}

/** 同名团队 fixture（P3 消歧例）：两租户下各一个「默认团队」（seeded 同名实测场景） */
function makeSameNameMe(): Me {
  const base = makeMeFixture({ teamPerms: ['session:create'] });
  return {
    ...base,
    tenants: [
      { id: 't-1', name: 'walk-t3', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
      { id: 't-2', name: 'default', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
    ],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: 'walk-t3', name: '默认团队', roleCode: 'team_admin', roleName: '团队管理员', perms: ['session:create'] },
      { id: 'tm-2', tenantId: 't-2', tenantName: 'default', name: '默认团队', roleCode: 'team_admin', roleName: '团队管理员', perms: ['session:create'] },
    ],
  };
}

function jsonResponse(payload: unknown): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data: payload }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

/**
 * GLOBALVIEW 一期：按路径分流——`/api/sessions?`（聚合会话）走响应队列（复读末项）；
 * `/api/projects`（聚合项目清单，分组域）回 Page 包装；`/teams/:id/projects`、
 * `/teams/:id/providers`（创建面清单）回裸数组；其余按用例给的项目/供应商 fixture。
 */
function makeSidebarFetch(
  /** 聚合会话响应 **payload**（{items, nextCursor} 或任意 data）——Response body 一次性，
   * 切档复读同一实例会 9001，工厂每次调用新建 Response */
  sessionResponses: Array<unknown>,
  opts?: { projects?: unknown[]; providers?: unknown[]; allProjects?: unknown[] },
): { fetchImpl: typeof fetch; queue: Array<unknown> } {
  const queue = [...sessionResponses];
  const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
    const path = typeof input === 'string' ? input : String(input);
    if (path.startsWith('/api/projects')) {
      return jsonResponse({ items: opts?.allProjects ?? opts?.projects ?? PROJECTS_FIXTURE, next_cursor: null });
    }
    if (path.includes('/providers')) return jsonResponse(opts?.providers ?? PROVIDERS_FIXTURE);
    if (path.includes('/projects')) return jsonResponse(opts?.projects ?? PROJECTS_FIXTURE);
    if (queue.length > 1) return jsonResponse(queue.shift()!);
    return jsonResponse(queue[0]!);
  }) as unknown as typeof fetch;
  return { fetchImpl, queue };
}

// 注：vitest 5 的 ReturnType<typeof vi.fn> 宽化为 Mock<Procedure | Constructable>，
// 不可赋给 ApiClient 的 fetchImpl（typeof fetch）——与 LoginPage.test 一致用 typeof fetch。
function renderSidebar(fetchImpl: typeof fetch, initialEntries: string[] = ['/']) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  // 测试壳：与真实 AppShell 同构（侧栏 + Outlet），侧栏导航/高亮在真实路由语境下验证
  function TestShell() {
    return (
      <div>
        <AppSidebar
          collapsed={false}
          drawerOpen={false}
          onToggleCollapsed={() => {}}
          onCloseDrawer={() => {}}
        />
        <Outlet />
      </div>
    );
  }
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={initialEntries}>
        {/* 批5-1 antd 上下文（Modal 换装）：关掉两汉字按钮自动插空格（保持 DOM 文本/无障碍名） */}
        <ConfigProvider autoInsertSpaceInButton={false}>
          <Routes>
            <Route element={<TestShell />}>
              <Route path="/" element={<div>主页空态</div>} />
              <Route path="/sessions/:id" element={<div>聊天页</div>} />
              <Route path="/account" element={<div>账户页</div>} />
            </Route>
          </Routes>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('AppSidebar（应用壳侧栏 · GLOBALVIEW 一期聚合读面）', () => {
  // 会话类用例统一装载授权 me（teamId=tm-1、持 session:create 写码）；无 me 用例单独构造
  beforeEach(async () => {
    resetMe();
    localStorage.removeItem('adk.lastCreateTeam');
    localStorage.removeItem('adk.lastProjectTeamId');
    await setupMe(makeMeFixture({ teamPerms: ['session:create'] }));
  });

  it('渲染会话列表（标题/时间短格式 + 行形态 sb-session；数据走聚合端点）', async () => {
    const { fetchImpl } = makeSidebarFetch([
      {
        items: [
          { id: 's-1', teamId: 'tm-1', title: '重构认证模块', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', teamId: 'tm-1', title: '写部署文档', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        nextCursor: null,
      },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('重构认证模块')).toBeInTheDocument());
    expect(screen.getByText('写部署文档')).toBeInTheDocument();
    expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?before=&limit=100', expect.anything());
    // 行形态：sb-session 语言（dot + 标题 + mono 时间）
    const row = screen.getByText('重构认证模块').closest('a');
    expect(row?.className).toContain('sb-session');
    expect(row?.querySelector('.sb-session-time')).not.toBeNull();
    expect(row?.querySelector('.sb-dot')).not.toBeNull();
  });

  it('空列表显示引导文案', async () => {
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('暂无会话，点击上方新建')).toBeInTheDocument());
  });

  it('新建会话 POST 后跳转聊天页（W-NEW-04/05：弹窗自动关闭 + 列表刷新拉到新会话）', async () => {
    const { fetchImpl } = makeSidebarFetch([
      { items: [], nextCursor: null },
      { id: 's-new', title: '', lastActiveAt: '2026-11-22T08:00:00Z' },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('button', { name: '新建会话' })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: '新建会话' }));
    await waitFor(() => expect(screen.getByText('聊天页')).toBeInTheDocument());
    // FE3 必选语义：单默认项目直建——POST 仍团队前缀（GLOBALVIEW 写路径不变）
    expect(fetchImpl).toHaveBeenCalledWith(
      '/api/teams/tm-1/sessions',
      expect.objectContaining({ json: { source: 1, projectId: 'pj-default', providerId: 'pv-1' } }),
    );
    // W-NEW-04：成功后弹窗自动关闭（不再停留）
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    // W-NEW-05：列表刷新拉取（首页重载语义=替换）——末次调用变为聚合刷新 GET
    await waitFor(() =>
      expect(fetchImpl).toHaveBeenLastCalledWith('/api/sessions?before=&limit=100', expect.anything()),
    );
  });

  it('点击加载更多携带 nextCursor 续拉（聚合游标全局序）', async () => {
    const { fetchImpl } = makeSidebarFetch([
      {
        items: [{ id: 's-1', teamId: 'tm-1', title: '第一页', lastActiveAt: '2026-11-22T08:00:00Z' }],
        nextCursor: '1',
      },
      {
        items: [{ id: 's-2', teamId: 'tm-1', title: '第二页', lastActiveAt: '2026-11-21T08:00:00Z' }],
        nextCursor: null,
      },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('第一页')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '加载更多' }));
    await waitFor(() => expect(screen.getByText('第二页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith('/api/sessions?before=1&limit=100', expect.anything());
  });

  it('当前会话行高亮（/sessions/:id 直达）', async () => {
    const { fetchImpl } = makeSidebarFetch([
      {
        items: [
          { id: 's-1', teamId: 'tm-1', title: '当前会话', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', teamId: 'tm-1', title: '其他会话', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        nextCursor: null,
      },
    ]);
    renderSidebar(fetchImpl, ['/sessions/s-1']);
    await waitFor(() => expect(screen.getByText('当前会话')).toBeInTheDocument());
    const activeRow = screen.getByText('当前会话').closest('a');
    expect(activeRow?.className).toContain('active');
    expect(activeRow?.getAttribute('data-active')).toBe('true');
    const otherRow = screen.getByText('其他会话').closest('a');
    expect(otherRow?.className).not.toContain('active');
  });

  it('点击会话行跳转聊天页', async () => {
    const { fetchImpl } = makeSidebarFetch([
      { items: [{ id: 's-9', teamId: 'tm-1', title: '可跳转会话', lastActiveAt: '2026-11-22T08:00:00Z' }], nextCursor: null },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('可跳转会话')).toBeInTheDocument());
    await userEvent.click(screen.getByText('可跳转会话'));
    expect(screen.getByText('聊天页')).toBeInTheDocument();
  });

  it('QA-DEF-P2-11 行内重命名：回车确认发 PATCH（空格裁剪）', async () => {
    const { fetchImpl } = makeSidebarFetch([
      { items: [{ id: 's-1', teamId: 'tm-1', title: '旧标题', lastActiveAt: '2026-11-22T08:00:00Z' }], nextCursor: null },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByRole('button', { name: '重命名 旧标题' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '重命名 旧标题' }));
    const input = screen.getByLabelText('重命名会话') as HTMLInputElement;
    expect(input.value).toBe('旧标题');
    await userEvent.type(input, '新标题');
    await userEvent.keyboard('{Enter}');
    await waitFor(() =>
      expect(fetchImpl).toHaveBeenCalledWith(
        '/api/sessions/s-1',
        expect.objectContaining({ method: 'PATCH', json: { title: '旧标题新标题' } }),
      ),
    );
  });

  it('QA-DEF-P2-11 行删除：确认弹窗后发 DELETE', async () => {
    const { fetchImpl } = makeSidebarFetch([
      { items: [{ id: 's-1', teamId: 'tm-1', title: '待删会话', lastActiveAt: '2026-11-22T08:00:00Z' }], nextCursor: null },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByRole('button', { name: '删除 待删会话' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '删除 待删会话' }));
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() =>
      expect(fetchImpl).toHaveBeenCalledWith(
        '/api/sessions/s-1',
        expect.objectContaining({ method: 'DELETE' }),
      ),
    );
    expect(screen.queryByRole('button', { name: '确认删除' })).toBeNull();
  });

  it('QA-DEF-P2-11 权限代理：无 session:create 码行操作不渲染', async () => {
    const { fetchImpl } = makeSidebarFetch([
      { items: [{ id: 's-1', teamId: 'tm-1', title: '只读会话', lastActiveAt: '2026-11-22T08:00:00Z' }], nextCursor: null },
    ]);
    // 覆写 beforeEach 的授权装载：查看者（无 session:create 码）→ 行操作不渲染
    await setupMe(makeMeFixture({ teamPerms: ['menu:projects'] }));
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('只读会话')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: /重命名/ })).toBeNull();
    expect(screen.queryByRole('button', { name: /删除/ })).toBeNull();
  });

  it('W-NEW-01 单飞闸：在途创建请求挂起时二次点击不再触发（一条点击只走一条路径）', async () => {
    // 1 项目 + 2 供应商 → 弹窗路径；首次 POST 挂起（永不解析）模拟 W-NEW-01 场景
    const postCalls: Array<{ path: string; method?: string }> = [];
    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: { method?: string }) => {
      const path = typeof input === 'string' ? input : String(input);
      const method = init?.method ?? 'GET';
      if (path.startsWith('/api/projects')) {
        return jsonResponse({
          items: PROJECTS_FIXTURE.concat([{ id: 'pj-2', tenantId: 't-1', teamId: 'tm-1', name: 'E2E演示项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' }]),
          next_cursor: null,
        });
      }
      if (path.includes('/providers')) return jsonResponse(PROVIDERS_FIXTURE.map((p, i) => (i === 0 ? { ...p, id: 'pv-2' } : p)));
      if (path.includes('/projects')) return jsonResponse(PROJECTS_FIXTURE.concat([{ id: 'pj-2', tenantId: 't-1', teamId: 'tm-1', name: 'E2E演示项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' }]));
      if (method === 'POST') {
        postCalls.push({ path, method });
        return new Promise<Response>(() => {}); // 挂起不回包（W-NEW-01 复现场景）
      }
      return jsonResponse({ items: [], nextCursor: null });
    }) as unknown as typeof fetch;
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getAllByText('新建会话').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建会话')[0]!);
    // 弹窗路径：弹窗开启、零请求（入口校验通过但创建尚未发起）
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(postCalls.length).toBe(0);
    // 侧栏钮在弹窗开着时禁用（单飞闸：不可能再触发第二条路径）
    expect(screen.getByRole('button', { name: '新建会话' })).toBeDisabled();
    // 弹窗内发起创建（POST 挂起 → creating=true → 创建钮 loading+disabled 单飞锁死）
    // （loading 态按钮可访问名带 loading 前缀——用 /创建/ 正则定位）
    const createBtn = within(screen.getByRole('dialog')).getByRole('button', { name: /创建/ });
    await userEvent.click(createBtn);
    await waitFor(() => expect(postCalls.length).toBe(1));
    expect(createBtn).toBeDisabled();
    // 挂起期间二次点击不可达（按钮禁用=单飞闸本身），postCalls 恒 1
    expect(postCalls.length).toBe(1);
  });

  it('页面导航：页脚账户入口跳账户页（批5-3 清理后唯一账户入口）', async () => {
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('link', { name: '账户与设置' })).toBeInTheDocument(),
    );
    // 冗余 nav「账户」已退役（入口归页脚）
    expect(screen.queryByRole('link', { name: '账户' })).toBeNull();
    await userEvent.click(screen.getByRole('link', { name: '账户与设置' }));
    expect(screen.getByText('账户页')).toBeInTheDocument();
  });

  it('批5-3 菜单清理：会话 nav 退役——轨头「会话列表」即总览链接', async () => {
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('link', { name: '会话列表' })).toBeInTheDocument(),
    );
    // 独立「会话」nav 链接已并入轨头（二合一）
    expect(screen.queryByRole('link', { name: '会话' })).toBeNull();
  });

  it('主题切换钮：点击翻转 html[data-theme]', async () => {
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    const themeBtn = await screen.findByRole('button', { name: '切换主题' });
    const before = document.documentElement.dataset.theme;
    await userEvent.click(themeBtn);
    expect(document.documentElement.dataset.theme).not.toBe(before);
    // 持久化写入（useTheme 契约）
    expect(['light', 'dark']).toContain(localStorage.getItem('adk.theme'));
  });

  // ── GLOBALVIEW 一期降级与聚合断言 ──

  it('无团队上下文：空态引导 + 聚合请求降级（服务端回空页）+ 新建按钮禁用', async () => {
    // 无 me（如仅平台管理员）：resetMe 后不装载 me——空态引导；聚合 GET 照发
    //（服务端按空团队集回空页，无 404 噪音）
    resetMe();
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    expect(await screen.findByText('选择租户与团队后查看会话')).toBeInTheDocument();
    expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?before=&limit=100', expect.anything());
    const newBtn = screen.getByRole('button', { name: '新建会话' });
    expect(newBtn).toBeDisabled();
    expect(newBtn).toHaveAttribute('title', '选择租户与团队后可新建会话');
  });

  it('有团队但无 session:create 码：列表照常拉取（纯成员语义），新建禁用 + 无权限 tooltip', async () => {
    resetMe();
    // teamPerms 空：成员身份在（可列——B 口径列表无码要求），但无写码
    await setupMe(makeMeFixture({ teamPerms: [] }));
    const { fetchImpl } = makeSidebarFetch([{ items: [], nextCursor: null }]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?before=&limit=100', expect.anything()));
    expect(await screen.findByText('暂无会话，点击上方新建')).toBeInTheDocument();
    const newBtn = screen.getByRole('button', { name: '新建会话' });
    expect(newBtn).toBeDisabled();
    expect(newBtn).toHaveAttribute('title', '当前角色无会话创建权限');
  });

  it('聚合列表加载失败（ApiError）：呈现「会话列表加载失败」，新建按钮不受影响', async () => {
    // 真实链路：httpFetch 把错误信封归一为 ApiError 抛出——测试用同构构造
    const { ApiError } = await import('@/api/client');
    const fetchImpl = vi.fn().mockRejectedValue(
      new ApiError({ code: 3002, message: '资源不存在', detail: null, traceId: '' }, 404),
    );
    renderSidebar(fetchImpl);
    await screen.findByText('会话列表加载失败', {}, { timeout: 3000 });
    // 新建按钮不受列表错误影响（独立门控：有团队有码 → 可用）
    expect(screen.getByRole('button', { name: '新建会话' })).not.toBeDisabled();
  });

  // ── 分组形态（批5-3 项目分组 + GLOBALVIEW 两级）──

  it('单团队退化扁平项目分组：组头=项目名+计数+折叠，未 projectId 行落未分组兜底', async () => {
    const { fetchImpl } = makeSidebarFetch([
      {
        items: [
          { id: 's-1', teamId: 'tm-1', title: '默认项目会话', projectId: 'pj-default', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', teamId: 'tm-1', title: '异项目会话', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        nextCursor: null,
      },
    ]);
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('默认项目会话')).toBeInTheDocument());
    // 组头：项目名（PROJECTS_FIXTURE pj-default）+ 计数；未 projectId 的行落「未分组」兜底组
    expect(screen.getByText('默认项目')).toBeInTheDocument();
    expect(screen.getByText('未分组')).toBeInTheDocument();
    expect(screen.getByText('默认项目会话').closest('.sb-pgroup')).toBeTruthy();
    // 折叠交互：点组头收起组体（会话行隐藏），再点展开
    // （组头名精确匹配——行操作 aria 含会话标题「默认项目会话」，正则会撞名）
    const head = screen.getByRole('button', { name: '默认项目1' });
    await userEvent.click(head);
    expect(screen.queryByText('默认项目会话')).toBeNull();
    await userEvent.click(head);
    expect(screen.getByText('默认项目会话')).toBeInTheDocument();
    // 项目过滤下拉已由分区承担退役（旧锚点不再存在）
    expect(screen.queryByLabelText('按项目过滤会话')).toBeNull();
  });

  it('GLOBALVIEW 跨团队分组：多团队=团队→项目两级（团队头+计数+组内项目组）', async () => {
    await setupMe(makeMultiMe());
    const { fetchImpl } = makeSidebarFetch(
      [
        {
          items: [
            { id: 's-1', teamId: 'tm-1', title: '团队一会话', projectId: 'pj-default', lastActiveAt: '2026-11-22T08:00:00Z' },
            { id: 's-2', teamId: 'tm-2', title: '团队二会话', projectId: 'pj-t2', lastActiveAt: '2026-11-22T09:00:00Z' },
          ],
          nextCursor: null,
        },
      ],
      {
        allProjects: [
          PROJECTS_FIXTURE[0]!,
          { id: 'pj-t2', tenantId: 't-2', teamId: 'tm-2', name: '二队项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
        ],
      },
    );
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('团队一会话')).toBeInTheDocument());
    // 两级形态：团队头（join me.teams 取名；sb-tsection-name 作用域——工作区 pill 同名文案）
    expect(screen.getByText('团队一', { selector: '.sb-tsection-name' })).toBeInTheDocument();
    expect(screen.getByText('团队二', { selector: '.sb-tsection-name' })).toBeInTheDocument();
    expect(screen.getByText('二队项目')).toBeInTheDocument();
    expect(screen.getByText('团队二会话').closest('.sb-tsection')).toBeTruthy();
    expect(screen.getByText('团队一会话').closest('.sb-pgroup')).toBeTruthy();
  });

  it('P3 同名团队消歧：组头同名碰撞加租户名前缀（walk-t3 / 默认团队 vs default / 默认团队），不碰撞维持纯名', async () => {
    await setupMe(makeSameNameMe());
    const { fetchImpl } = makeSidebarFetch(
      [
        {
          items: [
            { id: 's-1', teamId: 'tm-1', title: 'walk 会话', projectId: 'pj-a', lastActiveAt: '2026-11-22T08:00:00Z' },
            { id: 's-2', teamId: 'tm-2', title: 'default 会话', projectId: 'pj-b', lastActiveAt: '2026-11-22T09:00:00Z' },
          ],
          nextCursor: null,
        },
      ],
      {
        allProjects: [
          { id: 'pj-a', tenantId: 't-1', teamId: 'tm-1', name: 'walk 项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
          { id: 'pj-b', tenantId: 't-2', teamId: 'tm-2', name: 'default 项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
        ],
      },
    );
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByText('walk 会话')).toBeInTheDocument());
    // 碰撞 → 两段式堆叠（owner 裁定废除斜杠拼接串）：租户名小字独立行 + 团队名主行
    const headNames = screen.getAllByText('默认团队', { selector: '.sb-tsection-name' });
    expect(headNames).toHaveLength(2);
    expect(screen.getByText('walk-t3', { selector: '.sb-tsection-sub' })).toBeInTheDocument();
    expect(screen.getByText('default', { selector: '.sb-tsection-sub' })).toBeInTheDocument();
    // 斜杠拼接串形态退役（两租户名都不以「租户 / 团队」串出现）
    expect(screen.queryByText('walk-t3 / 默认团队')).not.toBeInTheDocument();
    expect(screen.queryByText('default / 默认团队')).not.toBeInTheDocument();
    // 不碰撞（上一例 团队一/团队二）→ 纯名形态维持（本例反向断言：无同名「walk 项目」组头文本污染）
    expect(screen.queryByText('walk 项目', { selector: '.sb-tsection-name' })).not.toBeInTheDocument();
  });

  // ── GLOBALVIEW ③：创建弹窗跨团队 ──

  it('多项目新建：弹窗预选默认项目，切换选择后 projectId 随 body 上行', async () => {
    const { fetchImpl } = makeSidebarFetch(
      [{ items: [], nextCursor: null }],
      {
        projects: [
          { ...PROJECTS_FIXTURE[0]! },
          {
            id: 'pj-2',
            tenantId: 't-1',
            teamId: 'tm-1',
            name: '官网重构',
            description: null,
            createdBy: 'u-1',
            archivedAt: null,
            createdAt: '2026-12-14T08:00:00Z',
            updatedAt: '2026-12-14T08:00:00Z',
          },
        ],
      },
    );
    renderSidebar(fetchImpl);
    await waitFor(() =>
      expect(screen.getByRole('button', { name: '新建会话' })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: '新建会话' }));
    await screen.findByText('选择项目（必选；已预选团队默认项目）：');
    const projectSelect = screen.getByLabelText('新建会话选择项目');
    expect(projectSelect).toHaveValue('pj-default');
    // 单团队：团队选择器不渲染（零负担）
    expect(screen.queryByLabelText('新建会话选择团队')).toBeNull();
    await userEvent.selectOptions(projectSelect, 'pj-2');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    // W-NEW-05：创建成功后 load('') 刷新列表——POST 已在先前断言
    expect(fetchImpl).toHaveBeenCalledWith(
      '/api/teams/tm-1/sessions',
      expect.objectContaining({ json: { source: 1, projectId: 'pj-2', providerId: 'pv-1' } }),
    );
  });

  it('GLOBALVIEW 创建弹窗跨团队：显式选团队重载清单，POST 目标团队前缀+记忆上次', async () => {
    await setupMe(makeMultiMe());
    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: { method?: string }) => {
      const path = typeof input === 'string' ? input : String(input);
      if (path.startsWith('/api/projects')) return jsonResponse({ items: PROJECTS_FIXTURE, next_cursor: null });
      if (path.includes('/providers')) {
        // 团队一：2 供应商（多供应商→弹窗路径，避开单供应商直建快路径）；
        // 弹窗内切团队二后按其拉取——返回不同 id 便于断言重载
        if (path.includes('/teams/tm-2/')) {
          return jsonResponse([{ ...PROVIDERS_FIXTURE[0]!, id: 'pv-t2', name: '二队供应商' }]);
        }
        return jsonResponse(
          PROVIDERS_FIXTURE.concat([{ ...PROVIDERS_FIXTURE[0]!, id: 'pv-2', name: '备用代理' }]),
        );
      }
      if (path.includes('/teams/tm-2/projects')) {
        return jsonResponse([
          { id: 'pj-t2', tenantId: 't-2', teamId: 'tm-2', name: '二队项目', description: null, createdBy: 'u-1', archivedAt: null, createdAt: '2026-12-14T08:00:00Z', updatedAt: '2026-12-14T08:00:00Z' },
        ]);
      }
      if (path.includes('/projects')) return jsonResponse(PROJECTS_FIXTURE);
      if (init?.method === 'POST') {
        return jsonResponse({ id: 's-new2', title: '', lastActiveAt: '2026-11-22T08:00:00Z' });
      }
      return jsonResponse({ items: [], nextCursor: null });
    }) as unknown as typeof fetch;
    renderSidebar(fetchImpl);
    await waitFor(() => expect(screen.getByRole('button', { name: '新建会话' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '新建会话' }));
    // 多团队：团队选择器显示（初始=当前团队一）
    const teamSelect = await screen.findByLabelText('新建会话选择团队');
    expect(teamSelect).toHaveValue('tm-1');
    await userEvent.selectOptions(teamSelect, 'tm-2');
    // 清单随团队重载（供应商/项目均换档）
    await waitFor(() => expect(screen.getByLabelText('新建会话选择供应商')).toHaveValue('pv-t2'));
    expect(screen.getByLabelText('新建会话选择项目')).toHaveValue('pj-t2');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    // POST 走目标团队前缀（写路径团队域，聚合只读）
    await waitFor(() =>
      expect(fetchImpl).toHaveBeenCalledWith(
        '/api/teams/tm-2/sessions',
        expect.objectContaining({ json: { source: 1, projectId: 'pj-t2', providerId: 'pv-t2' } }),
      ),
    );
    // 记忆上次创建团队
    expect(localStorage.getItem('adk.lastCreateTeam')).toBe('tm-2');
  });
});
