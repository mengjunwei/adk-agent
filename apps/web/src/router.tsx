import { Navigate, Outlet, Route, Routes } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { RequirePerm } from '@/auth/RequirePerm';
import { LoginPage } from '@/pages/LoginPage';
import { HomePage } from '@/pages/HomePage';
import { ChatPage } from '@/pages/ChatPage';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { AccountPage } from '@/pages/AccountPage';
import { TenantsPage } from '@/pages/platform/TenantsPage';
import { AccountsPage } from '@/pages/platform/AccountsPage';
import { TeamsPage } from '@/pages/tenant/TeamsPage';
import { TenantMembersPage } from '@/pages/tenant/TenantMembersPage';
import { RolesPage } from '@/pages/tenant/RolesPage';
import { TeamMembersPage } from '@/pages/team/TeamMembersPage';
import { SkillsPage } from '@/pages/team/SkillsPage';
import { McpServersPage } from '@/pages/team/McpServersPage';
import { ProvidersPage } from '@/pages/team/ProvidersPage';
import { ProjectsPage } from '@/pages/team/ProjectsPage';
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
          {/* 组织与权限管理页（A1 Task 5.2）：入口可见性由菜单码（menus.ts 注册表 +
              RequirePerm 同一判定语义）收口；页内写操作再按资源码门控 */}
          <Route
            path="/platform/tenants"
            element={
              <RequirePerm code="menu:tenants" scope="platform">
                <TenantsPage />
              </RequirePerm>
            }
          />
          <Route
            path="/platform/accounts"
            element={
              <RequirePerm code="menu:accounts" scope="platform">
                <AccountsPage />
              </RequirePerm>
            }
          />
          <Route
            path="/tenants/:tenantId/teams"
            element={
              <RequirePerm code="menu:teams" scope="tenant">
                <TeamsPage />
              </RequirePerm>
            }
          />
          <Route
            path="/tenants/:tenantId/members"
            element={
              <RequirePerm code="menu:tenant_members" scope="tenant">
                <TenantMembersPage />
              </RequirePerm>
            }
          />
          <Route
            path="/tenants/:tenantId/roles"
            element={
              <RequirePerm code="menu:roles" scope="tenant">
                <RolesPage />
              </RequirePerm>
            }
          />
          <Route
            path="/teams/:teamId/members"
            element={
              <RequirePerm code="menu:team_members" scope="team">
                <TeamMembersPage />
              </RequirePerm>
            }
          />
          {/* FE2：skill / MCP 管理（团队强绑定；可见性 = 列表可读码，写操作页内再按 manage 码门控） */}
          <Route
            path="/teams/:teamId/skills"
            element={
              <RequirePerm code="skill:read" scope="team">
                <SkillsPage />
              </RequirePerm>
            }
          />
          <Route
            path="/teams/:teamId/mcp-servers"
            element={
              <RequirePerm code="mcp:read" scope="team">
                <McpServersPage />
              </RequirePerm>
            }
          />
          <Route
            path="/teams/:teamId/providers"
            element={
              <RequirePerm code="provider:read" scope="team">
                <ProvidersPage />
              </RequirePerm>
            }
          />
          <Route
            path="/teams/:teamId/projects"
            element={
              <RequirePerm code="menu:projects" scope="team">
                <ProjectsPage />
              </RequirePerm>
            }
          />
        </Route>
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
