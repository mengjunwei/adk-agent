import { useCallback, useEffect, useRef, useState } from 'react';
import { Link, useLocation, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { Page, SessionDto } from '@/api/types';
import { useTheme } from '@/theme';

const PAGE_SIZE = 20;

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

function MessageSquareIcon({ size = 15 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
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
  const [page, setPage] = useState<Page<SessionDto> | null>(null);
  // 游标为 string（phase4 定稿 Option<String>）：首页空串，翻页透传上页 nextCursor
  const [cursor, setCursor] = useState('');
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  // 新建会话防陈旧回包：请求序号取回时校验
  const createSeq = useRef(0);

  // 当前会话 id：/sessions/:id 与 /sessions/:id/settings 都高亮所属会话行
  const activeMatch = location.pathname.match(/^\/sessions\/([^/]+)/);
  const activeId = activeMatch ? activeMatch[1] : null;

  const load = useCallback(
    (nextCursor: string) => {
      void client
        // 后端游标参数名为 before（routes/sessions.rs ListQuery），值为 RFC3339 时间串：
        // 必须 encodeURIComponent——未编码的 '+' 会被 query 解码为空格致解析失败静默拉第一页
        .httpFetch<Page<SessionDto>>(
          `/api/sessions?before=${encodeURIComponent(nextCursor)}&limit=${PAGE_SIZE}`,
        )
        .then((data) => {
          // 清错误放在异步回调内：effect 体内同步 setState 会触发 react-hooks/set-state-in-effect
          setLoadError(null);
          setPage(data);
        })
        .catch(() => setLoadError('会话列表加载失败'));
    },
    [client],
  );

  useEffect(() => {
    load(cursor);
  }, [load, cursor]);

  const createSession = async () => {
    if (creating) return;
    setCreating(true);
    const seq = ++createSeq.current;
    try {
      const created = await client.httpFetch<SessionDto>('/api/sessions', {
        json: { source: 1 },
      });
      if (seq !== createSeq.current) return;
      navigate(`/sessions/${created.id}`);
      onCloseDrawer();
    } catch {
      setLoadError('新建会话失败，请稍后重试');
    } finally {
      if (seq === createSeq.current) setCreating(false);
    }
  };

  const openSession = (id: string) => {
    navigate(`/sessions/${id}`);
    onCloseDrawer();
  };

  const navHomeActive = location.pathname === '/';
  const navAccountActive = location.pathname === '/account';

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

      {/* 新建会话（主操作钮） */}
      <button
        type="button"
        className="sb-new"
        title={collapsed ? '新建会话' : undefined}
        onClick={() => void createSession()}
        disabled={creating}
      >
        <PlusIcon />
        <span className="hide-c">{creating ? '创建中…' : '新建会话'}</span>
      </button>

      {/* 页面导航 */}
      <Link to="/" className={`sb-nav${navHomeActive ? ' active' : ''}`} onClick={onCloseDrawer}>
        <span className="sb-nav-icon"><MessageSquareIcon /></span>
        <span className="hide-c">会话</span>
      </Link>
      <Link to="/account" className={`sb-nav${navAccountActive ? ' active' : ''}`} onClick={onCloseDrawer}>
        <span className="sb-nav-icon"><UserIcon /></span>
        <span className="hide-c">账户</span>
      </Link>
      <div className="sb-divider" />

      {/* 会话轨道 */}
      <div className="sb-sessions-head hide-c">会话列表</div>
      <div className="sb-sessions" data-testid="sidebar-sessions">
        {loadError ? <div className="sb-error">{loadError}</div> : null}
        {page && page.items.length === 0 && !loadError ? (
          <div className="sb-sessions-empty hide-c">暂无会话，点击上方新建</div>
        ) : null}
        {(page?.items ?? []).map((s) => {
          const active = s.id === activeId;
          return (
            <a
              key={s.id}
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
          );
        })}
        {/* 加载更多（游标分页：还有下一页时展示） */}
        {page?.nextCursor != null ? (
          <button type="button" className="sb-more hide-c" onClick={() => setCursor(page.nextCursor ?? '')}>
            加载更多
          </button>
        ) : null}
      </div>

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
