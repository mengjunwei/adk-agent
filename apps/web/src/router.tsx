import { Navigate, Outlet, Route, Routes, useLocation, useParams } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { RequirePermRoute } from '@/auth/RequirePermRoute';
import { RequirePerm } from '@/auth/RequirePerm';
import { LoginPage } from '@/pages/LoginPage';
import { HomePage } from '@/pages/HomePage';
import { SessionsPage } from '@/pages/SessionsPage';
import { AttachmentsPage } from '@/pages/AttachmentsPage';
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
import {
  CapabilitiesLegacyRedirect,
  CapabilitiesPage,
  CapabilitiesRedirect,
} from '@/pages/team/CapabilitiesPage';
import { ProvidersPage } from '@/pages/team/ProvidersPage';
import { ProjectsPage } from '@/pages/team/ProjectsPage';
import { AppShell } from '@/components/AppShell';

export function RequireAuth() {
  if (tokenStore.accessToken === null) return <Navigate to="/login" replace />;
  return <Outlet />;
}

/** 旧团队域成员路径 redirect（item 45 FE-5 深链保活）：/teams/:teamId/members →
 * 平路径 /members?teamId=:teamId（团队语境改由 query 显式承载，不再走路径参数）。 */
export function TeamMembersRedirect() {
  const { teamId } = useParams<{ teamId: string }>();
  const { search } = useLocation();
  const q = new URLSearchParams(search);
  if (teamId) q.set('teamId', teamId);
  const qs = q.toString();
  return <Navigate to={`/members${qs ? `?${qs}` : ''}`} replace />;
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
          {/* 附件库（item 316 G7 F-1）：复用 menu:sessions 作路由门（D-316-4）；
              聚合读面（本人 + 可读会话协作臂），无团队路径语境 */}
          <Route
            path="/attachments"
            element={
              <RequirePermRoute permAny={['menu:sessions']}>
                <AttachmentsPage />
              </RequirePermRoute>
            }
          />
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
          {/* 团队域路由（item 45 FE-5 平路径化 / D-4）：聚合读面路径去 teamId 参
              （聚合端点按成员集语义服务，路径不携带团队语境）；守卫沿用 FE-3 并集判码
              （permAny → canAnyTeamPerm，与 menus.ts 团队域节点同源同判）。
              旧 /teams/:teamId/* 路径保留 redirect 保深链（站内外旧链接不断） */}
          <Route
            path="/members"
            element={
              <RequirePermRoute permAny={['menu:team_members']}>
                <TeamMembersPage />
              </RequirePermRoute>
            }
          />
          {/* 能力管理（Skill/MCP/插件三合一——cortex 形态借面：单页聚合 tab 内嵌原三页）：
              入页门控=permAny 任一命中（skill:read ∨ mcp:read ∨ skill:manage，页内自闸
              ForbiddenPage），tab 无码者由各页自身接口 fail-closed 兜底；旧团队域路由
              redirect 保深链（站内外旧链接不断，/capabilities 无 query 落默认首 tab） */}
          <Route path="/capabilities" element={<CapabilitiesPage />} />
          <Route
            path="/providers"
            element={
              <RequirePerm permAny={['provider:read']}>
                <ProvidersPage />
              </RequirePerm>
            }
          />
          <Route
            path="/projects"
            element={
              <RequirePerm permAny={['menu:projects']}>
                <ProjectsPage />
              </RequirePerm>
            }
          />
          {/* 旧团队域路径 redirect（FE-5 深链保活） */}
          <Route path="/teams/:teamId/members" element={<TeamMembersRedirect />} />
          <Route path="/teams/:teamId/capabilities" element={<CapabilitiesLegacyRedirect />} />
          <Route path="/teams/:teamId/skills" element={<CapabilitiesRedirect tab="skills" />} />
          <Route path="/teams/:teamId/mcp-servers" element={<CapabilitiesRedirect tab="mcp" />} />
          <Route path="/teams/:teamId/plugins" element={<CapabilitiesRedirect tab="plugins" />} />
          <Route path="/teams/:teamId/providers" element={<Navigate to="/providers" replace />} />
          <Route path="/teams/:teamId/projects" element={<Navigate to="/projects" replace />} />
        </Route>
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
