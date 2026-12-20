import { Navigate, Outlet, Route, Routes } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { RequirePermRoute } from '@/auth/RequirePermRoute';
import { RequirePerm } from '@/auth/RequirePerm';
import { LoginPage } from '@/pages/LoginPage';
import { HomePage } from '@/pages/HomePage';
import { SessionsPage } from '@/pages/SessionsPage';
import { ChatPage } from '@/pages/ChatPage';
import { AccountPage } from '@/pages/AccountPage';
import { TenantsPage } from '@/pages/platform/TenantsPage';
import { AccountsPage } from '@/pages/platform/AccountsPage';
import { TeamsPage } from '@/pages/tenant/TeamsPage';
import { TenantMembersPage } from '@/pages/tenant/TenantMembersPage';
import { RolesPage } from '@/pages/tenant/RolesPage';
import { AuditLogsPage } from '@/pages/tenant/AuditLogsPage';
import { RulesPage } from '@/pages/tenant/RulesPage';
import { SchedulesPage } from '@/pages/tenant/SchedulesPage';
import { TeamMembersPage } from '@/pages/team/TeamMembersPage';
import { SkillsPage } from '@/pages/team/SkillsPage';
import { McpServersPage } from '@/pages/team/McpServersPage';
import { ProvidersPage } from '@/pages/team/ProvidersPage';
import { PluginsPage } from '@/pages/team/PluginsPage';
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
          <Route path="/sessions" element={<SessionsPage />} />
          <Route path="/sessions/:id" element={<ChatPage />} />
          <Route path="/account" element={<AccountPage />} />
          {/* 组织与权限管理页（A1 Task 5.2）：入口可见性由菜单码（menus.ts 注册表 +
              RequirePermRoute 同一判定语义；路由级「码源已下发但无码」→ ForbiddenPage，
              区块级维持 RequirePerm null 隐藏）收口；页内写操作再按资源码门控 */}
          <Route
            path="/platform/tenants"
            element={
              <RequirePermRoute code="menu:tenants" scope="platform">
                <TenantsPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/platform/accounts"
            element={
              <RequirePermRoute code="menu:accounts" scope="platform">
                <AccountsPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/teams"
            element={
              <RequirePermRoute code="menu:teams" scope="tenant">
                <TeamsPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/members"
            element={
              <RequirePermRoute code="menu:tenant_members" scope="tenant">
                <TenantMembersPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/roles"
            element={
              <RequirePermRoute code="menu:roles" scope="tenant">
                <RolesPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/audit-logs"
            element={
              <RequirePermRoute code="audit:read" scope="tenant">
                <AuditLogsPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/rules"
            element={
              <RequirePermRoute code="rules:manage" scope="tenant">
                <RulesPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/tenants/:tenantId/schedules"
            element={
              <RequirePermRoute code="scheduler:manage" scope="tenant">
                <SchedulesPage />
              </RequirePermRoute>
            }
          />
          <Route
            path="/teams/:teamId/members"
            element={
              <RequirePermRoute code="menu:team_members" scope="team">
                <TeamMembersPage />
              </RequirePermRoute>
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
            path="/teams/:teamId/plugins"
            element={
              <RequirePerm code="skill:manage" scope="team">
                <PluginsPage />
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
