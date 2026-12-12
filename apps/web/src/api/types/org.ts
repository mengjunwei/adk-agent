// 组织与权限域前端类型（A1 Task 5.1 前端先行）。
// ⚠️ wire 侧 MeDto / TenantDto / TeamDto / MemberDto / RoleDto / PermItemDto / AccountDto
// 属计划 Task 4.2（后端第二段），落地后本文件替换为 ts-rs 生成物并改由
// '@/api/types' 汇总导出——字段形状以该 DTO 定稿为准，此处与 spec
// §5.3 / routes/admin.rs 实际 JSON 对齐。
//
// 契约出入登记（对齐 main 现状 2a14788）：
// - listTenants 实际返回 {id, name}（无 createdAt）；
// - listAccounts 实际返回 {id, username, displayName, isAdmin}（计划 AccountDto 为
//   isPlatformAdmin/disabled/createdAt——users 全局化 Task 4.1 后对齐）；
// - perm-tree 实际返回 {code, parentId, kind, scope}，目录外历史码 scope 为 null。

/** GET /api/auth/me 的 MeDto（spec §5.3：tenants[].perms 租户作用域权限集、
 * teams[].perms 合并后的团队作用域权限集——前端菜单/路由/按钮显隐唯一数据源）。 */
export interface MeUser {
  id: string;
  username: string;
  displayName: string;
}

export interface MeTenant {
  id: string;
  name: string;
  roleCode: string;
  roleName: string;
  perms: string[];
}

export interface MeTeam {
  id: string;
  tenantId: string;
  tenantName: string;
  name: string;
  roleCode: string;
  roleName: string;
  perms: string[];
}

export interface MeDto {
  user: MeUser;
  isPlatformAdmin: boolean;
  tenants: MeTenant[];
  teams: MeTeam[];
}

/** GET /api/tenants（routes/admin.rs list_tenants 实际形状）。 */
export interface TenantDto {
  id: string;
  name: string;
  /** 计划 Task 4.2 TenantDto 补充字段（现端点不返回，前端不依赖） */
  createdAt?: string;
}

/** GET /api/tenants/{tenantId}/teams（计划 §5.2 形状；端点待后端 Task 4.4）。 */
export interface TeamDto {
  id: string;
  tenantId: string;
  name: string;
  createdAt?: string;
  archivedAt?: string | null;
}

/** 成员行（计划 MemberDto；roleCode 供前端角色语义判断）。 */
export interface MemberDto {
  userId: string;
  username: string | null;
  displayName: string;
  roleId: string;
  roleCode: string;
  roleName: string;
  joinedAt: string;
}

/** 角色行（routes/admin.rs role_json 实际形状：scope 1 租户级 / 2 团队级）。 */
export interface RoleDto {
  id: string;
  code: string;
  name: string;
  scope: number;
  builtin: boolean;
  menuPerms: string[];
  resourcePerms: string[];
}

/** GET /api/perm-tree（routes/admin.rs perm_tree 实际形状；kind 1 菜单 / 2 资源，
 * scope "platform" | "tenant" | "team"，目录外历史码 scope 为 null）。 */
export interface PermItemDto {
  code: string;
  parentId: string | null;
  kind: number;
  scope: string | null;
}

/** GET /api/users（routes/admin.rs list_users 实际形状；users 全局化后由
 * 计划 AccountDto 接替）。 */
export interface AccountDto {
  id: string;
  username: string | null;
  displayName: string;
  isAdmin: boolean;
}
