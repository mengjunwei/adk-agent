import { Navigate, Outlet, Route, Routes } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { LoginPage } from '@/pages/LoginPage';
import { SessionListPage } from '@/pages/SessionListPage';
import { ChatPage } from '@/pages/ChatPage';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { AccountPage } from '@/pages/AccountPage';

export function RequireAuth() {
  if (tokenStore.accessToken === null) return <Navigate to="/login" replace />;
  return <Outlet />;
}

export function AppRouter() {
  return (
    <Routes>
      <Route path="/login" element={<LoginPage />} />
      <Route element={<RequireAuth />}>
        <Route path="/" element={<SessionListPage />} />
        <Route path="/sessions/:id" element={<ChatPage />} />
        <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
        <Route path="/account" element={<AccountPage />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
