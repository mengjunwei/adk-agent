import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useLocation, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import { ApiError } from '@/api/client';
import type { Page, ProjectDto, ProviderDto, SessionDto } from '@/api/types';
import { ContextSwitcher } from '@/components/ContextSwitcher';
import { usePerm } from '@/auth/meStore';
import { visibleMenus, type MenuNode } from '@/menus';
import { Modal, Button } from 'antd';
import { Icon } from './feIcons';
import { msg } from '@/feedback';
import { useTheme } from '@/theme';

// 批5-3 续（参照 cortex 会话列表）：大页 100 条供项目分组预览，「加载更多」游标续拉保留
const PAGE_SIZE = 100;

/** 侧栏行时间（对齐参考侧栏 formatSessionTime：当日 HH:MM / 跨日 M/D，mono 短格式） */
function formatSideTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '--';
  const p = (n: number) => String(n).padStart(2, '0');
  const now = new Date();
  if (d.toDateString() === now.toDateString()) {
    return `${p(d.getHours())}:${p(d.getMinutes())}`;
  }
  return `${d.getMonth() + 1}/${d.getDate()}`;
}

/** 图标（线性 SVG，无新依赖） */
function PlusIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M5 12h14" />
      <path d="M12 5v14" />
    </svg>
  );
}

function UserIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2" />
      <circle cx="12" cy="7" r="4" />
    </svg>
  );
}

function ChevronIcon({ dir }: { dir: 'left' | 'right' }) {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {dir === 'left' ? <path d="m15 18-6-6 6-6" /> : <path d="m9 18 6-6-6-6" />}
    </svg>
  );
}

/** 组织管理菜单图标（线性 SVG，按菜单 key 映射；无新依赖） */
function MenuIcon({ menuKey }: { menuKey: string }) {
  const common = {
    width: 15,
    height: 15,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.5,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    'aria-hidden': true,
  };
  if (menuKey === 'tenants') {
    return (
      <svg {...common}>
        <path d="M3 21h18" />
        <path d="M5 21V5a2 2 0 0 1 2-2h6a2 2 0 0 1 2 2v16" />
        <path d="M15 9h4a2 2 0 0 1 2 2v10" />
        <path d="M9 7h2M9 11h2M9 15h2" />
      </svg>
    );
  }
  if (menuKey === 'teams') {
    return (
      <svg {...common}>
        <rect x="3" y="3" width="8" height="8" rx="1.5" />
        <rect x="13" y="3" width="8" height="8" rx="1.5" />
        <rect x="3" y="13" width="8" height="8" rx="1.5" />
        <rect x="13" y="13" width="8" height="8" rx="1.5" />
      </svg>
    );
  }
  if (menuKey === 'roles') {
    return (
      <svg {...common}>
        <circle cx="8" cy="15" r="4" />
        <path d="m10.8 12.2 8-8" />
        <path d="m15.5 7.5 3 3" />
        <path d="m18.5 4.5 2 2" />
      </svg>
    );
  }
  // members / accounts 共用双人形
  return (
    <svg {...common}>
      <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
      <circle cx="9" cy="7" r="4" />
      <path d="M22 21v-2a4 4 0 0 0-3-3.87" />
      <path d="M16 3.13a4 4 0 0 1 0 7.75" />
    </svg>
  );
}

/** 品牌四方格 logo（empty-ornament 母题小号） */
function LogoMark() {
  return (
    <span className="sb-logo" aria-hidden="true">
      <i /><i /><i /><i />
    </span>
  );
}

/**
 * 常驻侧栏（应用壳，形态对齐参考实现 AppSidebar）：
 * 头部品牌 + 收起/展开；新建会话主操作钮；页面导航（会话/账户）；
 * 会话轨道（列表/游标加载更多/当前会话高亮）；页脚主题切换 + 账户入口。
 * 会话列表数据链路承接原列表页（GET /api/sessions 游标分页 + POST 新建）。
 * 当前会话高亮：壳层无路由参数，按路径前缀解析（/sessions/:id 与其 settings 页）。
 */
export function AppSidebar(props: {
  collapsed: boolean;
  drawerOpen: boolean;
  onToggleCollapsed(): void;
  onCloseDrawer(): void;
}) {
  const { collapsed, drawerOpen, onToggleCollapsed, onCloseDrawer } = props;
  const client = useApi();
  const navigate = useNavigate();
  const location = useLocation();
  const { theme, toggle: toggleTheme } = useTheme();
  // 组织上下文与权限（Task 4.4 契约切换）：会话列表/新建走团队前缀路由
  const { me, currentTenant, currentTeam } = usePerm();
  const teamId = currentTeam?.id ?? null;
  // 项目域（FE3 · 决策① 必选）：项目清单 = 新建选择器 + 会话分组组头的数据源；
  // teamId 变化即重拉（隔离口径）
  const [projects, setProjects] = useState<ProjectDto[] | null>(null);
  const [createProjectId, setCreateProjectId] = useState('');
  // 供应商（FE3 批4b · 决策① 同款必选语义）：新建会话必须绑定供应商（缺失 422）
  const [providers, setProviders] = useState<ProviderDto[] | null>(null);
  const [createProviderId, setCreateProviderId] = useState('');

  const loadProjects = useCallback(() => {
    // 无团队上下文不发请求；残留清单由渲染层按 teamId 遮蔽（过滤下拉与弹窗均以
    // teamId 为渲染前提）——避免 effect 内同步 setState（react-hooks 规则）
    if (!teamId) return;
    void client
      .listProjects(teamId)
      .then(setProjects)
      .catch(() => setProjects([]));
  }, [client, teamId]);

  const loadProviders = useCallback(() => {
    // 无团队上下文不发请求；残留清单由渲染层按 teamId/teamId 面遮蔽（同 loadProjects 口径）
    if (!teamId) return;
    void client
      .listProviders(teamId)
      .then((rows) => setProviders(rows.filter((p) => p.enabled)))
      .catch(() => setProviders([]));
  }, [client, teamId]);

  useEffect(() => {
    loadProjects();
    loadProviders();
  }, [loadProjects, loadProviders]);

  // 默认项目（bootstrap 必建，名字锚定；找不到则取首个——防御口径）
  const defaultProject = useMemo(
    () => projects?.find((p) => p.name === '默认项目') ?? projects?.[0] ?? null,
    [projects],
  );
  // 新建弹窗供应商预选：首个启用供应商；无启用供应商 = 引导先配置（方案 A）
  const enabledProviders = useMemo(() => providers?.filter((p) => p.enabled) ?? [], [providers]);
  // 写门控（C3 终稿 B 口径）：列表 = 纯成员语义（TeamCtx 成功即可列）；
  // 新建/上传 = session:create（403 语义仅写操作缺码），码级门控禁用按钮
  const canCreateSession = me != null && currentTeam != null && currentTeam.perms.includes('session:create');
  const [page, setPage] = useState<Page<SessionDto> | null>(null);
  // 游标为 string（phase4 定稿 Option<String>）：首页空串，翻页透传上页 nextCursor
  const [cursor, setCursor] = useState('');
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  // 新建会话防陈旧回包：请求序号取回时校验
  const createSeq = useRef(0);
  // QA-DEF-P2-11 会话行操作：行内重命名 + 删除确认（属主/管理员——前端以
  // session:create 码作按钮显隐代理，后端 require_write/require_delete 实闸）
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState('');
  const [removingSession, setRemovingSession] = useState<SessionDto | null>(null);
  // W-NEW-01 根因修复：creating（在途锁）与 createModalOpen（弹窗开关）解耦——
  // 原「一态两义」致弹窗开着时侧栏钮误显「创建中…」禁用（QA 观测的挂起假象）
  const [createModalOpen, setCreateModalOpen] = useState(false);

  // 当前会话 id：/sessions/:id 与 /sessions/:id/settings 都高亮所属会话行
  const activeMatch = location.pathname.match(/^\/sessions\/([^/]+)/);
  const activeId = activeMatch ? activeMatch[1] : null;

  const load = useCallback(
    (nextCursor: string) => {
      // 无团队上下文（如仅平台管理员）不发请求（PM 裁定 2：预期行为空态引导，非缺陷）；
      // 旧团队列表残留由渲染层按 !teamId 遮蔽（避免 effect 内同步 setState）
      if (!teamId) return;
      void client
        // 后端游标参数名为 before（routes/sessions.rs ListQuery），值为 RFC3339 时间串：
        // 必须 encodeURIComponent——未编码的 '+' 会被 query 解码为空格致解析失败静默拉第一页
        .httpFetch<Page<SessionDto>>(
          `/api/teams/${teamId}/sessions?before=${encodeURIComponent(nextCursor)}&limit=${PAGE_SIZE}`,
        )
        .then((data) => {
          // 清错误放在异步回调内：effect 体内同步 setState 会触发 react-hooks/set-state-in-effect
          setLoadError(null);
          // 累积语义（分组视图）：追加到既有 items，游标取本页返回
          setPage((prev) =>
            // 累积语义（分组视图）：追加到既有 items（data.items 缺失防御——POST 回包体
          // 被复读队列误当页数据时 items 为 undefined，?? [] 防 spread 炸）
          prev
            ? {
                items: [...prev.items, ...(data.items ?? [])],
                nextCursor: data.nextCursor,
              }
            : data,
          );
        })
        .catch((e: unknown) => {
          // 错误分层（C3 终稿 B）：非成员/不存在/已归档一律 404（3002 防探测）；403 语义
          // 仅写操作缺码，成员侧列表不出现——两分支文案统一「无权限访问该团队资源」
          if (e instanceof ApiError) setLoadError('无权限访问该团队资源');
          else setLoadError('会话列表加载失败');
        });
    },
    [client, teamId],
  );

  useEffect(() => {
    load(cursor);
  }, [load, cursor]);

  // 批5-3 续：按项目分组的会话分区（参照 cortex groupedSessions）
  // 组 = 项目清单全量（空项目也列「暂无会话」）+ 未分组兜底（projectId 不在清单内的防御面）；
  // 组排序 = 组内最新活跃时间倒序（纯前端 join 项目库取名，不动后端/wire）
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(new Set());
  const toggleGroup = (key: string) => {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  interface SessionGroup {
    key: string;
    name: string;
    sessions: SessionDto[];
    latest: number;
    hasActive: boolean;
  }
  const sessionGroups = useMemo<SessionGroup[]>(() => {
    const items = page?.items ?? [];
    const ts = (s: SessionDto) => new Date(s.lastActiveAt).getTime();
    const mk = (key: string, name: string, sessions: SessionDto[]): SessionGroup => ({
      key,
      name,
      sessions,
      latest: sessions.reduce((m, s) => Math.max(m, ts(s)), 0),
      hasActive: activeId != null && sessions.some((s) => s.id === activeId),
    });
    const known = new Map<string, SessionDto[]>();
    const unknown: SessionDto[] = [];
    for (const s of items) {
      const p = (projects ?? []).find((x) => x.id === s.projectId);
      if (p == null) unknown.push(s);
      else {
        const arr = known.get(p.id) ?? [];
        arr.push(s);
        known.set(p.id, arr);
      }
    }
    const groups = (projects ?? []).map((p) => mk(p.id, p.name, known.get(p.id) ?? []));
    if (unknown.length > 0) groups.push(mk('__ungrouped__', '未分组', unknown));
    return groups.sort((a, b) => b.latest - a.latest);
  }, [page, projects, activeId]);

  // FE3 必选语义：新建会话必须挂项目——单项目（默认项目兜底）直建零选择负担，
  // 多项目开选择弹窗（预选默认项目）；projectId 缺失 → 422、无效/异团队 → 404（R-b）
  const openCreate = () => {
    if (!teamId || !canCreateSession) return;
    // W-NEW-01 单飞闸：在途请求或弹窗开着时，再次点击直接忽略（一条点击只走一条路径）
    if (creating || createModalOpen) return;
    // 批4b 必选语义前置校验：无启用供应商 → 引导先配置（方案 A，非假播种）
    if ((enabledProviders.length ?? 0) === 0) {
      setLoadError('团队未配置模型供应商，请先在「模型供应商」页配置');
      return;
    }
    if ((projects?.length ?? 0) === 0) {
      setLoadError('项目清单加载中，请稍后重试');
      return;
    }
    // 单项目 + 单供应商（最常见起步态）：零选择负担直建
    if ((projects?.length ?? 0) <= 1 && enabledProviders.length === 1) {
      const pid = defaultProject?.id;
      const prid = enabledProviders[0]?.id;
      if (pid && prid) void doCreate(pid, prid);
      else setLoadError('清单加载中，请稍后重试');
      return;
    }
    setCreateProjectId(defaultProject?.id ?? projects![0]!.id);
    setCreateProviderId(enabledProviders[0]?.id ?? '');
    setCreateModalOpen(true);
  };

  const doCreate = async (projectId: string, providerId: string) => {
    // W-NEW-01 单飞闸：在途即拒（弹窗创建钮 loading 态 + 直建路径共用本守卫）
    if (!teamId || creating) return;
    setCreating(true);
    const seq = ++createSeq.current;
    try {
      // W-NEW-01 防挂起守卫：15s 无回包即解锁按钮并明示报错（迟到回包由 seq 守卫忽略，不导航）
      const created = await Promise.race([
        client.httpFetch<SessionDto>(`/api/teams/${teamId}/sessions`, {
          json: { source: 1, projectId, providerId },
        }),
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('创建超时，请稍后重试')), 15000),
        ),
      ]);
      if (seq !== createSeq.current) return;
      navigate(`/sessions/${created.id}`);
      onCloseDrawer();
      // W-NEW-04/05：创建成功 → 弹窗关闭 + 列表刷新（新会话即刻可见，无需手动 reload）
      setCreateModalOpen(false);
      load('');
    } catch (e: unknown) {
      // 迟到异常（seq 已过期）静默返回，防止陈旧状态覆盖新一轮操作
      if (seq !== createSeq.current) return;
      setLoadError(e instanceof Error ? e.message : '新建会话失败，请稍后重试');
    } finally {
      if (seq === createSeq.current) setCreating(false);
    }
  };

  const openSession = (id: string) => {
    navigate(`/sessions/${id}`);
    onCloseDrawer();
  };

  // QA-DEF-P2-11：行内重命名（回车确认/Esc 取消；空标题落「未命名会话」回退渲染）
  const confirmRename = async (s: SessionDto) => {
    try {
      await client.httpFetch(`/api/sessions/${s.id}`, { method: 'PATCH', json: { title: renameDraft.trim() } });
      msg.success('会话已重命名');
      setRenamingId(null);
      load(cursor);
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '重命名失败');
    }
  };
  // QA-DEF-P2-11：物理删除（确认弹窗后）；删当前打开会话跳回会话总览
  const doDeleteSession = async () => {
    if (!removingSession) return;
    const wasActive = removingSession.id === activeId;
    try {
      await client.httpFetch(`/api/sessions/${removingSession.id}`, { method: 'DELETE', json: {} });
      msg.success(`会话「${removingSession.title.length > 0 ? removingSession.title : '未命名会话'}」已删除`);
      setRemovingSession(null);
      load(cursor);
      if (wasActive) navigate('/');
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除会话失败');
    }
  };

  const navHomeActive = location.pathname === '/';

  // 组织管理菜单（A1 Task 5.1）：由注册表按 menu 码过滤渲染；无任何可见项不占位。
  const adminMenus: MenuNode[] = visibleMenus(me, currentTenant?.id ?? null, currentTeam?.id ?? null);
  const isMenuActive = (m: MenuNode): boolean => m.path != null && location.pathname === m.path;

  return (
    <aside
      className={`app-sidebar${collapsed ? ' collapsed' : ''}${drawerOpen ? ' drawer-open' : ''}`}
      data-testid="app-sidebar"
    >
      {/* 头部：logo + 品牌名 + 收起/展开 */}
      <div className="sb-head">
        <LogoMark />
        <div className="sb-title hide-c">
          <span className="sb-name">adk-agent</span>
          <span className="sb-kicker">AGENT CONSOLE</span>
        </div>
        <button
          type="button"
          className="sb-collapse"
          title={collapsed ? '展开侧栏' : '收起侧栏'}
          aria-label={collapsed ? '展开侧栏' : '收起侧栏'}
          onClick={onToggleCollapsed}
        >
          <ChevronIcon dir={collapsed ? 'right' : 'left'} />
        </button>
      </div>

      {/* 组织上下文切换器（当前租户/团队；无上下文时不渲染） */}
      <ContextSwitcher />

      {/* 新建会话（主操作钮；C3 终稿 B：session:create 仅守写操作——无团队上下文或
          当前角色无码时禁用 + tooltip 说明原因，预期行为非缺陷） */}
      <button
        type="button"
        className="sb-new"
        title={
          !teamId
            ? '选择租户与团队后可新建会话'
            : !canCreateSession
              ? '当前角色无会话创建权限'
              : collapsed
                ? '新建会话'
                : undefined
        }
        disabled={creating || createModalOpen || !teamId || !canCreateSession}
        onClick={openCreate}
      >
        <PlusIcon />
        <span className="hide-c">{creating ? '创建中…' : '新建会话'}</span>
      </button>

      {/* 页面导航（批5-3 清理：会话入口与会话轨二合一——轨头即总览链接；账户入口归页脚，
          消除「会话 nav + 会话列表轨」「账户 nav + 页脚账户」两组重复导航） */}

      {/* 管理入口组（menu 码过滤；批5-3 分组：治理面=组织管理，团队资源面=资源管理） */}
      {adminMenus.length > 0 ? (
        <>
          <div className="sb-divider" />
          <div className="sb-sessions-head hide-c">组织管理</div>
          {adminMenus
            .filter((m) => m.scope !== 'team')
            .map((m) => (
              <Link
                key={m.key}
                to={m.path ?? '#'}
                className={`sb-nav${isMenuActive(m) ? ' active' : ''}`}
                onClick={onCloseDrawer}
              >
                <span className="sb-nav-icon"><MenuIcon menuKey={m.key} /></span>
                <span className="hide-c">{m.label}</span>
              </Link>
            ))}
          {adminMenus.some((m) => m.scope === 'team') ? (
            <>
              <div className="sb-divider" />
              <div className="sb-sessions-head hide-c">资源管理</div>
              {adminMenus
                .filter((m) => m.scope === 'team')
                .map((m) => (
                  <Link
                    key={m.key}
                    to={m.path ?? '#'}
                    className={`sb-nav${isMenuActive(m) ? ' active' : ''}`}
                    onClick={onCloseDrawer}
                  >
                    <span className="sb-nav-icon"><MenuIcon menuKey={m.key} /></span>
                    <span className="hide-c">{m.label}</span>
                  </Link>
                ))}
            </>
          ) : null}
        </>
      ) : null}

      <div className="sb-divider" />

      {/* 会话轨道（批5-3：轨头即会话总览链接——原「会话」nav 与本头二合一） */}
      <Link
        to="/"
        className={`sb-sessions-head hide-c${navHomeActive ? ' active' : ''}`}
        onClick={onCloseDrawer}
      >
        会话列表
      </Link>
      {/* FE3 批5-3 续：项目过滤下拉退役——分组由项目分区承担（参照 cortex groupedSessions） */}
      <div className="sb-sessions" data-testid="sidebar-sessions">
        {loadError && teamId ? <div className="sb-error">{loadError}</div> : null}
        {!teamId && !loadError ? (
          <div className="sb-sessions-empty hide-c">选择租户与团队后查看会话</div>
        ) : null}
        {/* 项目分区（组头=项目名+计数+折叠 caret，含当前会话的组高亮；空项目列「暂无会话」） */}
        {teamId &&
          page != null &&
          sessionGroups.map((g) => {
            const collapsed = collapsedGroups.has(g.key);
            return (
              <div key={g.key} className="sb-pgroup">
                <button
                  type="button"
                  className={`sb-pgroup-head${g.hasActive ? ' active' : ''}`}
                  aria-expanded={!collapsed}
                  data-active={g.hasActive ? 'true' : 'false'}
                  onClick={() => toggleGroup(g.key)}
                >
                  <span className="sb-pgroup-caret" aria-hidden="true">
                    {collapsed ? '▸' : '▾'}
                  </span>
                  <span className="sb-pgroup-name">{g.name}</span>
                  <span className="sb-pgroup-count">{g.sessions.length}</span>
                </button>
                {!collapsed ? (
                  <div className="sb-pgroup-body">
                    {g.sessions.length === 0 ? (
                      <div className="sb-sessions-empty hide-c">暂无会话</div>
                    ) : (
                      g.sessions.map((s) => {
                        const active = s.id === activeId;
                        const editing = renamingId === s.id;
                        return (
                          <div key={s.id} className="sb-session-wrap">
                            {editing ? (
                              <input
                                className="form-control sb-rename-input"
                                autoFocus
                                value={renameDraft}
                                aria-label="重命名会话"
                                onChange={(e) => setRenameDraft(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter') void confirmRename(s);
                                  if (e.key === 'Escape') setRenamingId(null);
                                }}
                              />
                            ) : (
                              <a
                                href={`#/sessions/${s.id}`}
                                className={`sb-session${active ? ' active' : ''}`}
                                title={s.title.length > 0 ? s.title : '未命名会话'}
                                data-testid="sidebar-session"
                                data-active={active ? 'true' : 'false'}
                                onClick={(e) => {
                                  e.preventDefault();
                                  openSession(s.id);
                                }}
                              >
                                <span className={`sb-dot${active ? ' on' : ''}`} aria-hidden="true" />
                                <span className="sb-session-title">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                                <span className="sb-session-time">{formatSideTime(s.lastActiveAt)}</span>
                              </a>
                            )}
                            {/* QA-DEF-P2-11 行操作（悬停显隐；查看者无 session:create 码不渲染） */}
                            {canCreateSession && !editing ? (
                              <span className="sb-row-actions">
                                <button
                                  type="button"
                                  className="sb-row-btn"
                                  title="重命名"
                                  aria-label={`重命名 ${s.title.length > 0 ? s.title : '未命名会话'}`}
                                  onClick={() => {
                                    setRenamingId(s.id);
                                    setRenameDraft(s.title);
                                  }}
                                >
                                  <Icon name="pencil" size={13} />
                                </button>
                                <button
                                  type="button"
                                  className="sb-row-btn"
                                  title="删除"
                                  aria-label={`删除 ${s.title.length > 0 ? s.title : '未命名会话'}`}
                                  onClick={() => setRemovingSession(s)}
                                >
                                  <Icon name="trash" size={13} />
                                </button>
                              </span>
                            ) : null}
                          </div>
                        );
                      })
                    )}
                  </div>
                ) : null}
              </div>
            );
          })}
        {teamId && page && page.items.length === 0 && !loadError ? (
          <div className="sb-sessions-empty hide-c">暂无会话，点击上方新建</div>
        ) : null}
        {/* 加载更多（游标分页：还有下一页时展示） */}
        {teamId && page?.nextCursor != null ? (
          <button type="button" className="sb-more hide-c" onClick={() => setCursor(page.nextCursor ?? '')}>
            加载更多
          </button>
        ) : null}
      </div>

      {/* FE3/批4b：新建会话双必选（供应商 + 项目）——单项目单供应商零选择负担直建，
          多项时经本弹窗（供应商预选首个启用项、项目预选默认项目，均无「不挂」空项） */}
      <Modal
        open={createModalOpen}
        title="新建会话"
        destroyOnHidden
        onCancel={() => {
          setCreateModalOpen(false);
          setCreating(false);
        }}
        footer={
          <Button
            type="primary"
            loading={creating}
            disabled={!createProjectId || !createProviderId || creating}
            onClick={() => void doCreate(createProjectId, createProviderId)}
          >
            创建
          </Button>
        }
      >
        <div className="space-y-3">
          <div>
            <p className="mb-1 text-sm text-[var(--muted)]">
              选择供应商（必选；能力自动路由按其模型 tags 执行）：
            </p>
            <select
              className="form-control"
              aria-label="新建会话选择供应商"
              value={createProviderId}
              onChange={(e) => setCreateProviderId(e.target.value)}
            >
              {enabledProviders.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </div>
          <div>
            <p className="mb-1 text-sm text-[var(--muted)]">选择项目（必选；已预选团队默认项目）：</p>
            <select
              className="form-control"
              aria-label="新建会话选择项目"
              value={createProjectId}
              onChange={(e) => setCreateProjectId(e.target.value)}
            >
              {(projects ?? []).map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                  {p.archivedAt != null ? '（已归档）' : ''}
                </option>
              ))}
            </select>
          </div>
        </div>
      </Modal>

      {/* QA-DEF-P2-11：会话删除确认（物理清除，无级联面；删当前打开会话跳回总览） */}
      <Modal
        open={removingSession != null}
        title="删除会话"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        onOk={() => void doDeleteSession()}
        onCancel={() => setRemovingSession(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除会话「${removingSession && removingSession.title.length > 0 ? removingSession.title : '未命名会话'}」？该操作不可恢复。`}
        </p>
      </Modal>

      {/* 页脚：主题切换（自聊天页顶栏迁移）+ 账户入口 */}
      <div className="sb-footer">
        <button
          type="button"
          className="sb-foot-btn"
          aria-label="切换主题"
          title={theme === 'dark' ? '切换到浅色' : '切换到深色'}
          onClick={toggleTheme}
        >
          <span className="sb-nav-icon">{theme === 'dark' ? '☀' : '☾'}</span>
          <span className="hide-c">{theme === 'dark' ? '浅色' : '深色'}</span>
        </button>
        <Link to="/account" className="sb-foot-btn hide-c" onClick={onCloseDrawer}>
          <span className="sb-nav-icon"><UserIcon /></span>
          <span className="hide-c">账户与设置</span>
        </Link>
      </div>
    </aside>
  );
}
