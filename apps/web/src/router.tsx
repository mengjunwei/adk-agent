import { Navigate, Outlet, Route, Routes } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { LoginPage } from '@/pages/LoginPage';
import { HomePage } from '@/pages/HomePage';
import { ChatPage } from '@/pages/ChatPage';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { AccountPage } from '@/pages/AccountPage';
import { AppShell } from '@/components/AppShell';

export function RequireAuth() {
  if (tokenStore.accessToken === null) return <Navigate to="/login" replace />;
  return <Outlet />;
}

export function AppRouter() {
  return (
    <Routes>
      {/* 登录页：无侧栏的独立全屏页（壳层只在登录态业务路由上） */}
      <Route path="/login" element={<LoginPage />} />
      <Route element={<RequireAuth />}>
        <Route element={<AppShell />}>
          {/* /#/ 旧列表页语义由侧栏承载，路由保留为空态引导页 */}
          <Route path="/" element={<HomePage />} />
          <Route path="/sessions/:id" element={<ChatPage />} />
          <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
          <Route path="/account" element={<AccountPage />} />
        </Route>
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
