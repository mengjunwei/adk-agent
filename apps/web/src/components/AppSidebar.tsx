import { Link, useLocation, useNavigate } from 'react-router';
import { usePerm } from '@/auth/meStore';
import { visibleMenus, type MenuNode } from '@/menus';
import { useTheme } from '@/theme';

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
 * 常驻侧栏（应用壳）：头部品牌 + 收起/展开；新建会话主操作钮（跳会话管理页
 * /sessions——导航重设计形态①，侧栏会话区已退役，会话列表语义归 SessionsPage
 * 聚合管理页）；管理入口分组（组织管理/资源管理）；页脚主题切换 + 账户入口。
 */
export function AppSidebar(props: {
  collapsed: boolean;
  drawerOpen: boolean;
  onToggleCollapsed(): void;
  onCloseDrawer(): void;
}) {
  const { collapsed, drawerOpen, onToggleCollapsed, onCloseDrawer } = props;
  const navigate = useNavigate();
  const location = useLocation();
  const { theme, toggle: toggleTheme } = useTheme();
  const { me, currentTenant, currentTeam } = usePerm();
  const hasTeams = (me?.teams.length ?? 0) > 0;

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

      {/* GLOBALVIEW 收口：组织上下文切换器已退役（读面五类资源全量聚合，工作区 pill
          完成历史使命；团队域页页头兜底 TeamScopeSelect 亦随二期聚合接入收敛退役） */}


      {/* 页面导航（批5-3 清理：会话入口与会话轨二合一——轨头即总览链接；账户入口归页脚，
          消除「会话 nav + 会话列表轨」「账户 nav + 页脚账户」两组重复导航） */}

      {/* 新建会话（主操作钮 → 跳会话管理页 /sessions——导航重设计形态①：
          创建入口收敛到会话页三字段弹窗，侧栏不再承载创建逻辑） */}
      <button
        type="button"
        className="sb-new"
        title={!hasTeams ? '选择租户与团队后可新建会话' : collapsed ? '新建会话' : undefined}
        disabled={!hasTeams}
        onClick={() => {
          navigate('/sessions');
          onCloseDrawer();
        }}
      >
        <PlusIcon />
        <span className="hide-c">新建会话</span>
      </button>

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
