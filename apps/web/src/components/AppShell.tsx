import { useState } from 'react';
import { Outlet } from 'react-router';
import { AppSidebar } from '@/components/AppSidebar';
import { Toaster } from '@/components/ui-feedback';

const COLLAPSED_KEY = 'adk.sidebarCollapsed';

function readCollapsed(): boolean {
  try {
    return localStorage.getItem(COLLAPSED_KEY) === '1';
  } catch {
    return false;
  }
}

function HamburgerIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 6h18" />
      <path d="M3 12h18" />
      <path d="M3 18h18" />
    </svg>
  );
}

/**
 * 应用壳（对齐参考实现 app-layout）：常驻左侧栏 + 主区 flex 行布局。
 * 宽视口（>=768px）侧栏常驻，可收起为图标条（状态记忆 localStorage）；
 * 窄视口侧栏退场为滑出抽屉——主区左上浮动汉堡钮唤出，点遮罩或导航后收起。
 * 登录页不走本壳（路由层级：RequireAuth > AppShell > 业务页）。
 */
export function AppShell() {
  const [collapsed, setCollapsed] = useState(readCollapsed);
  // 窄屏抽屉：侧栏全部导航入口（行点击/页面导航/新建跳转）显式回调收起，
  // 遮罩点击兜底——无路由监听 effect（导航即归位，无级联渲染）
  const [drawerOpen, setDrawerOpen] = useState(false);

  const toggleCollapsed = () => {
    setCollapsed((v) => {
      const next = !v;
      try {
        localStorage.setItem(COLLAPSED_KEY, next ? '1' : '0');
      } catch {
        // localStorage 不可用：仅本次会话内生效
      }
      return next;
    });
  };

  return (
    <div className="app-shell">
      {/* 全局 toast 容器（FE1b：成功/失败反馈，顶部居中自消失） */}
      <Toaster />
      <AppSidebar
        collapsed={collapsed}
        drawerOpen={drawerOpen}
        onToggleCollapsed={toggleCollapsed}
        onCloseDrawer={() => setDrawerOpen(false)}
      />
      {drawerOpen ? (
        <div className="sidebar-mask" data-testid="sidebar-mask" onClick={() => setDrawerOpen(false)} />
      ) : null}
      <button
        type="button"
        className="sidebar-float-btn"
        aria-label="打开侧栏"
        title="打开侧栏"
        onClick={() => setDrawerOpen(true)}
      >
        <HamburgerIcon />
      </button>
      <main className="app-main">
        <Outlet />
      </main>
    </div>
  );
}
