# 组织与权限基座（A1）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
> 本计划在**主会话内串行执行**（用户要求：不派子代理、低并发）；用户已授权免确认 checkpoints，按 TDD 逐任务推进。

> **对账注记（2026-12-13 收口补勾）**：各 Task 步骤按实际落地提交补勾。落地合并为收口提交而非逐 Task 单独提交——Task 1.1–1.5 / 2.1 / 3.1–3.3 / 4.1 / 4.3–4.4 → `3b9097d`（http-api 组织与权限基座收口，77 文件）；Task 4.2 → `01cc3ee`（wire DTO + 协议 v7）；Task 4.5 → `22e17ab` + 定修 `c2d415d`（审计桥租户解析升位 + fork 种子唯一名，rerun25 全量绿）；「org」→「tenant_team」改名 → `36c36b1`；Task 5.1/5.2 → `2aaa6b3` + `c43699a`（FE1 两笔，pnpm 三绿 ×2）；Task 6.1 → `t1.6` 验证轮（fmt/clippy/-j4 全量/pnpm 复核）。权限码实际 30 码（本计划原写 31 系笔误，已修正）。

**Goal:** 把平台从「单租户 + `is_admin` 布尔」升级为「平台 / 租户 / 团队三级管理员 + 团队为资源归属域 + 菜单码与资源码分离 + 实例级共享」，并清掉运行时的默认租户硬编码。

**Architecture:** 新增 `teams` / `tenant_members` / `team_members`，用户全局化；`authz` crate 承载权限目录、判定引擎与组织管理服务；http-api 用三个路径提取器（`PlatformAdmin` / `TenantCtx` / `TeamCtx`）收口判定；工具集按团队惰性装配；审批门改为方法参数带租户。

**Tech Stack:** Rust 2024、SeaORM 2.0.4 + sea-orm-migration（SQLite / MySQL / PG 三方言）、axum 0.8、React 19 + Vite + vitest、ts-rs 10。

**Spec:** `docs/superpowers/specs/2026-12-12-org-rbac-foundation-design.md`（下文 § 引用均指该文件）。

## Global Constraints

- 分支 `feat/org-rbac-foundation`；**不合并到 main、不推送**。
- **不使用 `data/` 下的开发库**：迁移单向，验证一律用临时目录 / 临时文件库。
- 不引入新 crate 依赖、不引入前端新 npm 依赖；组织管理服务放进 `authz` crate（L3 域间禁止横向依赖，所以 `authz` 不依赖 `authn`，反之亦然）。
- 全库规范不变：UUIDv7 主键、外键、枚举 `SMALLINT + CHECK`、唯一键租户前导、软删不释放唯一键以外的语义。
- SQLite 迁移默认不开事务；`DROP TABLE` 在 `foreign_keys=ON` 下会级联子表——重建表必须在同一段多语句脚本里 `PRAGMA foreign_keys=OFF … ON`。
- 测试风格沿用仓库惯例：测试体内不用 `unwrap()/expect()`，用 `unwrap_or_else(|e| panic!("…: {e}"))`。
- 提交信息中文、动词前缀沿用仓库惯例（`feat(域): …` / `fix(域): …` / `docs: …` / `test(域): …`）。
- 每个阶段结束时该阶段触及的全部 crate 测试为绿才提交。

## 文件结构

**新建**

| 文件 | 职责 |
|---|---|
| `crates/db-migration/src/m20261212_000001_org_rbac.rs` | 迁移：新表、加列、资源表重建、数据回填 |
| `crates/db-migration/tests/org_migration_test.rs` | 迁移测试（含带子表数据的旧库升级） |
| `crates/db-entities/src/teams.rs`、`tenant_members.rs`、`team_members.rs` | 三个新实体 |
| `crates/authz/src/org.rs` | 组织管理服务（租户 / 团队 / 成员 / 角色 + 保护规则） |
| `crates/authz/tests/org_test.rs`、`engine_test.rs` | 引擎与组织服务测试 |
| `crates/http-api/src/context.rs` | `PlatformAdmin` / `TenantCtx` / `TeamCtx` / `SessionCtx` 提取器与审计作用域单元格 |
| `crates/http-api/src/routes/platform.rs`、`tenant.rs`、`team.rs`、`sharing.rs` | 平台 / 租户 / 团队 / 共享端点 |
| `crates/http-api/tests/org_routes_test.rs` | 新端点与越权用例 |
| `apps/web/src/auth/meStore.ts`、`MeContext.tsx`、`RequirePerm.tsx` | me 状态、上下文与权限钩子、路由守卫 |
| `apps/web/src/menus.ts` | 菜单注册表 |
| `apps/web/src/components/ContextSwitcher.tsx` | 租户 / 团队切换器 |
| `apps/web/src/components/ui.tsx` | 弹窗、表单字段、简单表格 |
| `apps/web/src/pages/platform/TenantsPage.tsx`、`AccountsPage.tsx` | 平台页面 |
| `apps/web/src/pages/tenant/TeamsPage.tsx`、`TenantMembersPage.tsx`、`RolesPage.tsx` | 租户页面 |
| `apps/web/src/pages/team/TeamMembersPage.tsx` | 团队页面 |

**删除**：`crates/db-entities/src/org_units.rs`、`org_unit_members.rs`、`user_roles.rs`；`crates/http-api/src/routes/admin.rs`（端点拆到 platform / tenant）。

**修改（主要）**：`authz/src/{lib,perms}.rs`、`authn/src/lib.rs`、`approval/src/lib.rs`、`agent/src/{deps,service}.rs`、`session/src/lib.rs`、`http-api/src/{lib,state,test_support}.rs` 与 `routes/{auth,sessions,run,providers,mcp_servers,skills,rules,schedules,audit_logs,uploads,goals,subagents}.rs`、`http-api/src/middleware/audit_mw.rs`、`server-core/src/lib.rs`、`goal/src/worker.rs`、`skill/src/{admin,runtime}.rs`、`mcp-admin/src/lib.rs`、`wire/src/{dto,export,lib}.rs`、`util/src/error.rs`、`bins/admin-cli/src/{main,lib}.rs`、`apps/web/src/{router,main}.tsx` 与 `components/AppSidebar.tsx`、`api/{client,hooks}.ts`。

---

## Stage 0：基线

- [x] **Step 1:** `cargo test -p authz -p authn -p db-migration -p db-entities --no-default-features --features sqlite` → 全绿（已确认）。

---

## Stage 1：附加式 schema 与引擎（现有行为不变）

### Task 1.1: 迁移第一部分 + 迁移测试

**Files:**
- Create: `crates/db-migration/src/m20261212_000001_org_rbac.rs`
- Modify: `crates/db-migration/src/lib.rs`（`pub mod` + `Migrator::migrations()` 末尾登记）
- Test: `crates/db-migration/tests/org_migration_test.rs`

**Interfaces — Produces（schema）:**
```sql
teams(id PK, tenant_id NOT NULL FK→tenants, name varchar(128) NOT NULL, created_by NOT NULL FK→users,
      created_at NOT NULL, archived_at NULL, UNIQUE(tenant_id,name))
tenant_members(tenant_id NOT NULL FK→tenants CASCADE, user_id NOT NULL FK→users CASCADE,
      role_id NOT NULL FK→roles, created_by NOT NULL FK→users, created_at NOT NULL, PK(tenant_id,user_id))
team_members(team_id NOT NULL FK→teams CASCADE, user_id NOT NULL FK→users CASCADE,
      role_id NOT NULL FK→roles, created_by NOT NULL FK→users, created_at NOT NULL, PK(team_id,user_id))
roles        + name varchar(128) NOT NULL DEFAULT '', + scope smallint NOT NULL DEFAULT 1 CHECK(scope IN(1,2)),
             + builtin boolean NOT NULL DEFAULT false, + created_at timestamptz NOT NULL DEFAULT now
perm_items   + kind smallint NOT NULL DEFAULT 2 CHECK(kind IN(1,2))
llm_providers / mcp_servers / skills / sessions
             + team_id uuid NOT NULL FK→teams, + visibility smallint NOT NULL DEFAULT 1 CHECK(visibility IN(1,2))
llm_providers / mcp_servers / skills  + owner_user_id uuid NOT NULL FK→users
UNIQUE(team_id, slug) 取代 UNIQUE(tenant_id, slug)（skills、mcp_servers）
```
`created_at` 的常量默认值在 ADD COLUMN 里三方言各写一个（PG `now()`、MySQL `CURRENT_TIMESTAMP`、SQLite `strftime('%Y-%m-%dT%H:%M:%fZ','now')`），回填步骤随后统一覆写。

- [x] **Step 1: 写失败的迁移测试**
  - `up_creates_org_tables_on_sqlite`：全量迁移后 `teams` / `tenant_members` / `team_members` 存在；`roles` 有 `scope`；`perm_items` 有 `kind`；四张资源表有 `team_id`、`visibility`。
  - `catalog_seeded_idempotently`：`perm_items` 含 `authz::perms::CATALOG` 全部码且 `kind` 正确；再次 `migrate` 不报错、行数不变。
  - `upgrade_preserves_child_rows`：连库后 `Migrator::up(conn, Some(9))` 停在旧 schema，插入 1 租户 / 2 用户（1 个 `is_admin`）/ 1 供应商 / 1 模型 / 2 会话 / 3 条 `session_events` / 1 附件 / 1 MCP / 1 skill；再 `Migrator::up(conn, None)`；断言：`session_events` 仍 3 行、附件仍 1 行、模型仍 1 行；四张资源表 `team_id` 全部等于该租户的「默认团队」；会话 `visibility = 2`、其余 `= 1`；`is_admin` 用户是 `tenant_admin` + 默认团队 `team_admin`，另一人是 `tenant_member` + `team_member`；`PRAGMA foreign_key_check` 无行；`skills` 的唯一索引是 `(team_id, slug)`。
- [x] **Step 2: 运行确认失败**：`cargo test -p db-migration --test org_migration_test` → 编译失败（模块不存在）。
- [x] **Step 3: 实现迁移**：
  1. 三张新表用 sea-query `Table::create()`（三库单一生成器通吃）。
  2. `roles` / `perm_items` 用 `ALTER TABLE ADD COLUMN`（带常量默认）。
  3. 四张资源表：SQLite 走单段脚本重建（FK OFF → 建 `_new` 表（列定义逐列复刻 init / skill 迁移）→ `INSERT … SELECT` → `DROP` 旧表 → `RENAME` → 重建索引与唯一约束 → `foreign_key_check` → FK ON）；PG / MySQL 用 `ADD COLUMN` + `ALTER COLUMN SET NOT NULL` + `ADD CONSTRAINT`。
  4. 回填 SQL（三方言）：每租户建默认团队（固定规则名「默认团队」，`created_by` 取该租户任一用户）→ 更新 `team_id` / `visibility` / `owner_user_id` → 删除 `superadmin` 角色 → 播种内置角色（见 Task 1.3 常量，经 `authz::perms` 不可用——db-migration 不依赖 authz，种子码以本迁移内的 `const` 字面量数组为准，Task 1.3 的 Rust 常量与之一致并由 `catalog_seeded_idempotently` 断言）→ 成员关系回填 → `grants.reader → viewer` → `perm_items.kind` 按 `menu:` 前缀回填。
- [x] **Step 4: 运行测试至通过。**
- [x] **Step 5: 提交** `feat(db): 组织与权限基座迁移第一部分——teams/成员表、roles/perm_items 加列、资源表挂团队（SQLite 关外键重建）+ 回填`

### Task 1.2: 实体

**Files:**
- Create: `crates/db-entities/src/teams.rs`、`tenant_members.rs`、`team_members.rs`
- Modify: `crates/db-entities/src/lib.rs`、`roles.rs`、`perm_items.rs`、`llm_providers.rs`、`mcp_servers.rs`、`skills.rs`、`sessions.rs`
- Delete: `org_units.rs`、`org_unit_members.rs`、`user_roles.rs`（延后到 Task 4.1，Stage 1 内保留文件只去掉导出会在别处编译失败——因此本任务**不删**，Task 4.1 统一删）

**Interfaces — Produces:**
```rust
// teams
pub struct Model { pub id: Uuid, pub tenant_id: Uuid, pub name: String, pub created_by: Uuid,
                   pub created_at: DateTimeUtc, pub archived_at: Option<DateTimeUtc> }
impl TenantScoped for Entity  // tenant_column = TenantId
// tenant_members（复合主键 (tenant_id, user_id)）
pub struct Model { pub tenant_id: Uuid, pub user_id: Uuid, pub role_id: Uuid, pub created_by: Uuid, pub created_at: DateTimeUtc }
// team_members（复合主键 (team_id, user_id)；租户维度经 teams join 取得）
pub struct Model { pub team_id: Uuid, pub user_id: Uuid, pub role_id: Uuid, pub created_by: Uuid, pub created_at: DateTimeUtc }
// roles 新增：name: String, scope: i16, builtin: bool, created_at: DateTimeUtc
// perm_items 新增：kind: i16
// 四张资源表新增：team_id: Uuid, visibility: i16；providers/mcp/skills 新增 owner_user_id: Uuid
```
- [x] Step 1: 给 `crates/db-entities/tests/entities_model_tool_test.rs` 追加用例 `org_entities_roundtrip`：插入 teams / tenant_members / team_members 行后读回相等；`sessions.team_id` 必填（缺省即插库失败）。运行确认失败。
- [x] Step 2: 写实体。运行 `cargo test -p db-entities` 至绿。
- [x] Step 3: 修编译：凡构造 `sessions` / `llm_providers` / `mcp_servers` / `skills` / `roles` / `perm_items` `ActiveModel` 的生产与测试代码补新字段（`team_id` 先用 `Uuid::nil()` 占位的做法**禁止**——测试夹具改为显式建租户 + 团队）。涉及夹具：`http-api/src/test_support.rs`、各 crate `tests/*`。
- [x] Step 4: 提交 `feat(db-entities): teams/tenant_members/team_members 实体 + roles/perm_items/资源表新列`

### Task 1.3: 权限目录

**Files:** Modify `crates/authz/src/perms.rs`；Test `crates/authz/tests/perms_test.rs`

**Interfaces — Produces:**
```rust
pub enum PermKind { Menu = 1, Resource = 2 }
pub enum PermScope { Platform, Tenant, Team }
pub struct PermDef { pub code: &'static str, pub kind: PermKind, pub scope: PermScope }
pub const CATALOG: &[PermDef];                    // spec §3.1 全量 30 码（QA 对账笔误修正：平台 5 / 租户 10 / 团队 15）
pub fn def(code: &str) -> Option<PermDef>;
pub enum RoleScope { Tenant = 1, Team = 2 }
pub struct BuiltinRole { pub code: &'static str, pub name: &'static str,
                         pub scope: RoleScope, pub perms: &'static [&'static str] }
pub const BUILTIN_ROLES: &[BuiltinRole];          // 4 个
// 门控常量
pub const TENANT_MANAGE / USER_MANAGE / TEAM_MANAGE / MEMBER_MANAGE / ROLE_MANAGE /
            TEAM_MANAGE_MEMBERS / AUDIT_READ / RULES_MANAGE / SCHEDULER_MANAGE /
            SESSION_CREATE / SESSION_MANAGE_ANY / PROVIDER_READ / PROVIDER_USE / PROVIDER_MANAGE /
            SKILL_READ / SKILL_USE / SKILL_MANAGE / MCP_READ / MCP_USE / MCP_MANAGE: &str;
/// 角色可持有的码：非平台码；租户级角色可持租户码 + 团队码；团队级角色只能持团队码。
pub fn role_may_hold(scope: RoleScope, code: &str) -> bool;
/// 播种权限目录（幂等）。
pub async fn seed_perm_items(db: &sea_orm::DatabaseConnection) -> util::AppResult<()>;
```
- [x] Step 1: 测试 `catalog_has_no_duplicates`、`builtin_role_codes_valid`（每个内置角色的码都在 CATALOG 且 `role_may_hold` 为真）、`team_member_preset_exact`（`team_member` 恰为 `session:create` + 6 个 `*:read/use` + `menu:sessions`）、`tenant_admin_covers_every_non_platform_code`。
- [x] Step 2: 确认失败 → 实现 → 通过 → 提交 `feat(authz): 权限目录（菜单码/资源码 + 作用域）与内置角色常量`

### Task 1.4: 判定引擎

**Files:** Modify `crates/authz/src/lib.rs`；Test `crates/authz/tests/engine_test.rs`（重写原 `authz_test.rs` 中仍适用的 grants 用例）

**Interfaces — Produces:**
```rust
pub enum Scope { Platform, Tenant(Uuid), Team(Uuid) }
pub struct TeamAccess { pub tenant_id: Uuid, pub perms: Arc<HashSet<String>>, pub is_member: bool }

impl GrantsBook {
    pub fn new(db: db_core::Database, cache: Arc<dyn kv_core::Cache<String, String>>) -> Self;
    pub async fn effective_perms(&self, user_id: Uuid, is_platform_admin: bool, scope: Scope)
        -> AppResult<Arc<HashSet<String>>>;
    pub async fn has_perm(&self, user_id: Uuid, is_platform_admin: bool, scope: &Scope, code: &str)
        -> AppResult<bool>;
    /// None = 团队不存在 / 已归档 / 用户不在其中（非成员且租户级角色未授予任何团队级码）
    pub async fn team_access(&self, user_id: Uuid, is_platform_admin: bool, team_id: Uuid)
        -> AppResult<Option<TeamAccess>>;
    /// None = 不是该租户成员
    pub async fn tenant_access(&self, user_id: Uuid, is_platform_admin: bool, tenant_id: Uuid)
        -> AppResult<Option<Arc<HashSet<String>>>>;
    pub async fn check(&self, tenant_id: Uuid, user_id: Uuid, resource_type: &str, resource_id: Uuid,
                       relation: &str) -> AppResult<bool>;
    pub async fn grant(&self, tenant_id: Uuid, user_id: Uuid, resource_type: &str, resource_id: Uuid,
                       relation: &str, created_by: Uuid) -> AppResult<Uuid>;
    pub async fn revoke(&self, tenant_id: Uuid, grant_id: Uuid) -> AppResult<()>;
    pub async fn grants_for(&self, resource_type: &str, resource_id: Uuid)
        -> AppResult<Vec<db_entities::grants::Model>>;
    pub async fn invalidate_user(&self, user_id: Uuid) -> AppResult<()>;
    pub async fn user_relation(&self, user_id: Uuid, resource_type: &str, resource_id: Uuid)
        -> AppResult<Option<String>>;   // "viewer" | "editor"，editor 优先
}
```
判定实现：缓存键 `authz:perms:{user_epoch}:{scope_key}:{user_id}`，值 = JSON 数组，TTL 30s；平台作用域 = `is_platform_admin ? 平台码全集 : ∅`；租户作用域 = `tenant_members` 行的 `role_permissions`；团队作用域 = 团队角色码 ∪ 租户角色码。`subject_type_code` 只认 `user`。

- [x] Step 1: 测试（内存 SQLite + MemoryCache；夹具用 `OrgService` 之外的最小 SQL）：`platform_code_requires_platform_admin`、`platform_admin_has_no_implicit_team_access`、`tenant_scope_reads_tenant_role`、`team_scope_unions_tenant_role`、`tenant_admin_role_applies_in_every_team`、`default_deny`、`team_access_none_for_outsider`、`team_access_some_for_tenant_admin_without_membership`、`invalidate_user_takes_effect_immediately`、`grant_check_and_relation`、`viewer_editor_relation_preference`。
- [x] Step 2: 确认失败 → 实现（删除 `user_org_closure` 与旧 `has_perm`）→ 通过。
- [x] Step 3: 提交 `feat(authz): 按作用域判定的授权簿——平台/租户/团队三级权限集 + 缓存失效`

### Task 1.5: 组织管理服务

**Files:** Create `crates/authz/src/org.rs`；Test `crates/authz/tests/org_test.rs`

**Interfaces — Produces:**
```rust
pub struct OrgService { db: db_core::Database, book: std::sync::Arc<GrantsBook> }
impl OrgService {
    pub fn new(db: db_core::Database, book: Arc<GrantsBook>) -> Self;
    // 租户（在调用方事务内执行；conn 实现 sea_orm::ConnectionTrait）
    pub async fn init_tenant_on<C: sea_orm::ConnectionTrait>(&self, conn: &C, name: &str,
        admin: Option<(Uuid /*user_id*/, Uuid /*actor*/)>) -> AppResult<db_entities::tenants::Model>;
    pub async fn init_tenant(&self, name: &str, admin: Option<(Uuid, Uuid)>) -> AppResult<...>;
    pub async fn list_tenants(&self) -> AppResult<Vec<db_entities::tenants::Model>>;
    pub async fn default_team_of(&self, tenant_id: Uuid) -> AppResult<Uuid>;
    // 团队
    pub async fn create_team(&self, tenant_id: Uuid, name: &str, actor: Uuid) -> AppResult<db_entities::teams::Model>;
    pub async fn list_teams(&self, tenant_id: Uuid) -> AppResult<Vec<db_entities::teams::Model>>;
    pub async fn update_team(&self, tenant_id: Uuid, team_id: Uuid, name: Option<&str>, archived: Option<bool>) -> AppResult<()>;
    // 成员
    pub async fn list_tenant_members(&self, tenant_id: Uuid) -> AppResult<Vec<MemberRow>>;
    pub async fn add_tenant_member(&self, tenant_id: Uuid, user_id: Uuid, role_code: &str, actor: Uuid) -> AppResult<()>;
    pub async fn set_tenant_member_role(&self, tenant_id: Uuid, user_id: Uuid, role_code: &str) -> AppResult<()>;
    pub async fn remove_tenant_member(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<()>;
    pub async fn list_team_members(&self, team_id: Uuid) -> AppResult<Vec<MemberRow>>;
    pub async fn add_team_member(&self, team_id: Uuid, user_id: Uuid, role_id: Uuid, actor: Uuid) -> AppResult<()>;
    pub async fn set_team_member_role(&self, team_id: Uuid, user_id: Uuid, role_id: Uuid) -> AppResult<()>;
    pub async fn remove_team_member(&self, team_id: Uuid, user_id: Uuid) -> AppResult<()>;
    pub async fn remove_user_everywhere(&self, user_id: Uuid) -> AppResult<()>;
    // 角色
    pub async fn list_roles(&self, tenant_id: Uuid, scope: Option<RoleScope>) -> AppResult<Vec<RoleRow>>;
    pub async fn create_role(&self, tenant_id: Uuid, code: &str, name: &str, scope: RoleScope,
                             perms: &[String], actor: Uuid) -> AppResult<RoleRow>;
    pub async fn update_role(&self, tenant_id: Uuid, role_id: Uuid, name: Option<&str>, perms: Option<&[String]>) -> AppResult<()>;
    pub async fn delete_role(&self, tenant_id: Uuid, role_id: Uuid) -> AppResult<()>;
}
pub struct MemberRow { pub user_id: Uuid, pub username: Option<String>, pub display_name: String,
                       pub role_id: Uuid, pub role_code: String, pub role_name: String, pub joined_at: DateTimeUtc }
pub struct RoleRow { pub id: Uuid, pub code: String, pub name: String, pub scope: RoleScope, pub builtin: bool,
                     pub menu_perms: Vec<String>, pub resource_perms: Vec<String> }
```
错误用 `util::AppError::Org(i32, String)`（本任务在 `crates/util/src/error.rs` 落变体与 `ErrorCode` 常量：`ORG_LAST_TENANT_ADMIN = 4701`、`ORG_BUILTIN_ROLE = 4702`、`ORG_ROLE_IN_USE = 4703`、`ORG_LAST_PLATFORM_ADMIN = 4704`、`ORG_NOT_TENANT_MEMBER = 4705`，HTTP 状态沿用 400）。

保护规则：内置角色拒改拒删（4702）；最后一个 `tenant_admin` 不可移除 / 降级（4701）；角色被成员引用拒删（4703）；团队成员必须是租户成员（4705）；`role_may_hold` 校验失败的码 → 1001 参数错误。所有写操作后对受影响用户 `book.invalidate_user`；角色权限变更对持有该角色的全部用户失效。

- [x] Step 1: 测试：`init_tenant_seeds_builtin_roles_and_default_team`、`init_tenant_twice_is_distinct_tenants`、`team_requires_tenant_member`、`add_team_member_rejects_outsider`、`last_tenant_admin_protected`、`builtin_role_is_immutable`、`role_in_use_cannot_be_deleted`、`custom_role_rejects_platform_code`、`team_scope_role_rejects_tenant_code`、`remove_tenant_member_cleans_teams`、`role_update_invalidates_members`。
- [x] Step 2 → 3 → 4：确认失败 → 实现 → 通过 → 提交 `feat(authz): 组织管理服务——租户/团队/成员/角色 + 保护规则`

---

## Stage 2：审批门去固化租户

### Task 2.1: 审批门方法带租户

**Files:** Modify `crates/approval/src/lib.rs`；调用点 `crates/server-core/src/lib.rs`（ApprovalFilterToolset 三组 + 测试夹具）、`crates/http-api/src/routes/run.rs`、`crates/http-api/src/test_support.rs`；测试 `crates/approval/tests/*.rs`、`crates/goal/tests/*.rs`、`crates/http-api/tests/{goals_route,approvals_route,http_flow}_test.rs`、`crates/server-core/src/lib.rs` 内测试。

**Interfaces — Produces:**
```rust
impl ApprovalGateImpl {
    pub fn new(db: db_core::Database) -> Self;                                    // 去掉 tenant 参数
    pub fn for_session(&self, tenant_id: Uuid, session_id: Uuid, user_id: Uuid) -> Arc<dyn ApprovalStore>;
    pub async fn adjudicate(&self, tenant_id: Uuid, tool: &str, cmd: &str) -> AppResult<Verdict>;
    pub async fn adjudicate_for(&self, tenant_id: Uuid, session_id: Uuid, user_id: Uuid, tool: &str, cmd: &str) -> AppResult<Verdict>;
    pub async fn standing_allow(&self, tenant_id: Uuid, session_id: Uuid, user_id: Uuid, tool: &str, cmd: &str) -> AppResult<Option<Verdict>>;
    pub async fn remember_standing_rule(&self, tenant_id: Uuid, user_id: Uuid, tool: &str, cmd: &str) -> AppResult<bool>;
    pub async fn remember_standing_rule_scoped(&self, tenant_id: Uuid, user_id: Uuid, session_id: Uuid, tool: &str, prefix: &str, scope: i16) -> AppResult<bool>;
    // 按 id / call_id 寻址的助手去掉租户过滤（id 是全局唯一 UUID）：
    pub async fn inbox_by_session(&self, session_id: Uuid) -> AppResult<Vec<InboxItem>>;
    pub async fn pending_by_address(&self, approval_id: &str) -> AppResult<Option<ApprovalRequest>>;
}
```
`Inner.tenant_id` 删除；`SessionScopedStore` 增加 `tenant_id` 字段，其 `record_pending` / `list_pending` / `decide_by_call` 用 `self.tenant_id`；宽接口 `cancel_pending` / `ownership*` / `decide_by_call` / `record_pending`（用 `req.tenant_id`）不再读实例租户。工具时裁决的租户取自 `ctx.app_name()`（平台身份约定 `app_name = tenant_id`，解析失败按非法请求拒绝）。

- [x] Step 1: 在 `crates/approval/tests/approval_test.rs` 增 `shell_rules_are_tenant_scoped`：两个租户各插一条相反的 shell 规则，`adjudicate(tenant_a, …)` 与 `adjudicate(tenant_b, …)` 结论相反。确认编译失败。
- [x] Step 2: 实现签名变更与去过滤；机械更新全部调用点（`adjudicate(` → `adjudicate(tenant, ` 等）。
- [x] Step 3: `cargo test -p approval -p tools -p goal -p http-api -p server-core -p builtin-tools` 至绿。
- [x] Step 4: 提交 `refactor(approval): 审批门去固化租户——规则裁决/常驻规则按租户参数化，会话视图带租户`

---

## Stage 3：按团队装配与后台 runner

### Task 3.1: 工具集按团队解析（agent 接口）

**Files:** Modify `crates/agent/src/deps.rs`、`crates/agent/src/service.rs`；调用点 `crates/http-api/src/routes/run.rs`、`crates/server-core/src/lib.rs`、`crates/http-api/src/test_support.rs`、`crates/agent/tests/*`

**Interfaces — Produces:**
```rust
#[async_trait::async_trait]
pub trait ToolsetSource: Send + Sync {
    async fn tools_for(&self, team_id: Uuid, tenant_id: Uuid) -> AppResult<TeamTools>;
}
pub struct TeamTools { pub toolset: Arc<dyn adk_core::Toolset>, pub skill_prompt_chars: u64 }
pub struct StaticToolset { inner: TeamTools }      // 单一工具集（测试 / 无 mcp、skill 的节点）
impl StaticToolset { pub fn new(toolset: Arc<dyn adk_core::Toolset>) -> Self }
// AgentDeps: `tools: Arc<dyn adk_core::Toolset>` → `tools: Arc<dyn ToolsetSource>`；删除 `skill_prompt_chars`
// AgentService::run 增 team_id 形参：
pub async fn run(&self, tenant_id: Uuid, team_id: Uuid, owner_user_id: Uuid, session_id: Uuid, input: RunInput, sink: &mut dyn EventSink) -> AppResult<()>;
```
- [x] Step 1: `crates/agent/tests/run_flow_test.rs` 增 `team_toolset_source_is_used`：注入记录型 `ToolsetSource`，run 后断言收到的 `(team_id, tenant_id)` 与 `run()` 入参一致。
- [x] Step 2 → 3：实现并更新调用点；`cargo test -p agent -p http-api` 至绿。
- [x] Step 4: 提交 `feat(agent): 工具集按团队解析（ToolsetSource）`

### Task 3.2: 团队工具集装配器 + skill/MCP 按团队供给

**Files:** Modify `crates/skill/src/admin.rs`、`runtime.rs`、`store.rs`；`crates/mcp-admin/src/lib.rs`；`crates/server-core/src/lib.rs`（`build_domain_services` 的 MCP / skill 装配段 + 新 `TeamToolsetSource`）；Test `crates/server-core/tests/team_toolset_test.rs`、`crates/skill/tests/*`、`crates/mcp-admin/tests/*`

**要点:**
- `SkillAdminService::tenant_dir(tenant)` → `team_dir(team)`；物化布局 `{root}/{team_id}/{slug}.md`；列表 / 对账 / 运行时索引全按 `team_id`。
- `McpAdminService::load_enabled_configs(tenant_id)` → `load_enabled_configs(team_id)`。
- `TeamToolsetSource { global_members, mcp: Option<…>, skill: Option<…>, cache: RwLock<HashMap<Uuid, Arc<TeamTools>>> }`：内置 + 浏览器成员全局共享；首次请求某团队时装配其 MCP + skill 并缓存；订阅 bus 失效（`mcp_servers` / `skills`）后清空该租户的缓存项。
- [x] Step 1: 测试 `two_teams_see_only_their_toolsets`（团队 A 有 skill `a-skill`、团队 B 有 `b-skill`，各自 `tools_for` 得到的 skill 目录互不可见）、`invalidation_rebuilds_team_toolset`。
- [x] Step 2 → 3 → 4：实现 → `cargo test -p skill -p mcp-admin -p server-core` 至绿 → 提交 `feat(server-core): 工具集按团队惰性装配 + skill/MCP 按团队供给`

### Task 3.3: web_fetch 与后台 runner 按 run 上下文解析

**Files:** Modify `crates/server-core/src/web_fetch.rs`、`crates/server-core/src/lib.rs`（`production_goal_runner_factory` → `RunnerProvider`）、`crates/goal/src/worker.rs`；Test `crates/goal/tests/worker_test.rs`、`crates/server-core/tests/goal_assembly_test.rs`

**Interfaces — Produces:**
```rust
// goal
pub struct RunIdentity<'a> { pub app_name: &'a str, pub user_id: &'a str, pub session_id: &'a str }
#[async_trait::async_trait]
pub trait RunnerProvider: Send + Sync {
    async fn runner_for(&self, run: &RunIdentity<'_>) -> AppResult<std::sync::Arc<adk_runner::Runner>>;
}
// GoalWorker::new(store, sessions, provider: Arc<dyn RunnerProvider>, outcome, cfg)
// worker 内按 (app_name, team) 缓存；RunActivityGuard 用当轮 Runner
// server-core
struct TeamRunnerProvider { … }   // tenant = parse(app_name)，team = sessions 行，模型按 tenant+session 解析，工具集走 TeamToolsetSource
// web_fetch：WebFetchBridge 去 tenant 字段，fetch 入参带 tenant_id
```
- [x] Step 1: 测试 `runner_is_resolved_per_run_identity`（两个租户的 run 拿到不同 Runner 句柄；同租户同团队复用）。
- [x] Step 2 → 3 → 4：实现 → `cargo test -p goal -p subagent -p scheduler -p server-core` 至绿 → 提交 `feat(goal): 后台 Runner 按 run 的租户与团队解析 + web_fetch 按会话租户解析模型`

---

## Stage 4：身份全局化与路由切换（最大的一段）

### Task 4.1: 迁移第二部分 + 用户全局化 + authn

**Files:**
- Modify: `crates/db-migration/src/m20261212_000001_org_rbac.rs`（追加 users 段）、`crates/db-entities/src/users.rs`、`lib.rs`；`crates/authn/src/lib.rs`；`bins/admin-cli/src/lib.rs`
- Delete: `crates/db-entities/src/org_units.rs`、`org_unit_members.rs`、`user_roles.rs`

**Interfaces — Produces:**
```rust
// users 实体：去 tenant_id；is_platform_admin: bool；disabled_at: Option<DateTimeUtc>；不再实现 TenantScoped
pub struct AuthPrincipal { pub user_id: Uuid, pub is_platform_admin: bool }
impl AuthService {
    pub async fn login(&self, username: &str, password: &str) -> AppResult<JwtSession>;
    pub async fn verify_access(&self, token: &str) -> AppResult<AuthPrincipal>;      // 停用即 401
    pub async fn issue_for_user(&self, user_id: Uuid) -> AppResult<JwtSession>;
    pub async fn consume_pairing_code(&self, code: &str) -> AppResult<()>;
    pub async fn first_active_user(&self) -> AppResult<Option<Uuid>>;
    pub async fn find_active_by_username(&self, username: &str) -> AppResult<Option<Uuid>>;
    pub async fn create_account_on<C: sea_orm::ConnectionTrait>(&self, conn: &C, username: &str, password: &str,
        display_name: Option<&str>, is_platform_admin: bool) -> AppResult<Uuid>;
    pub async fn list_accounts(&self, q: Option<&str>, limit: u64) -> AppResult<Vec<db_entities::users::Model>>;
    pub struct AccountPatch { pub display_name: Option<String>, pub password: Option<String>,
                              pub platform_admin: Option<bool>, pub disabled: Option<bool> }
    pub async fn update_account(&self, user_id: Uuid, patch: AccountPatch) -> AppResult<()>;
    pub async fn soft_delete_account(&self, user_id: Uuid) -> AppResult<()>;
    pub async fn platform_admin_count(&self) -> AppResult<u64>;
}
```
迁移 users 段（SQLite）：`DROP INDEX uq_users_tenant_username; CREATE UNIQUE INDEX uq_users_username ON users(username); ALTER TABLE users DROP COLUMN tenant_id; ALTER TABLE users RENAME COLUMN is_admin TO is_platform_admin; ALTER TABLE users ADD COLUMN disabled_at timestamp_with_time_zone_text;`（PG / MySQL 等价语句）。回填里 `is_admin` 的读取在该段之前完成。删 `user_roles` / `org_units` / `org_unit_members`。

- [x] Step 1: `org_migration_test.rs` 增 `users_become_global_without_touching_children`（旧库有引用 users 的子行；迁移后子行数不变、`username` 唯一索引在位、`is_platform_admin` 值等于旧 `is_admin`）。
- [x] Step 2: 实现 authn 改动；全仓机械修 `users::ActiveModel` 字面量（26 个文件：去 `tenant_id`、`is_admin` → `is_platform_admin`、补 `disabled_at: Set(None)`）。
- [x] Step 3: `cargo test -p authn -p db-migration -p db-entities` 至绿；此时 http-api / server-core 尚未切完，不要求全绿。
- [x] Step 4: 提交 `feat(authn): 用户全局化——去 tenant_id、is_platform_admin、disabled_at；账号管理接口`

### Task 4.2: 错误码、wire DTO 与协议版本

**Files:** Modify `crates/wire/src/{dto.rs,lib.rs,export.rs}`；Test `crates/wire/tests/dto_test.rs`

**Interfaces — Produces:**
```rust
// wire::PROTOCOL_VERSION = 7
#[derive(TS)] pub struct MeDto { user: MeUser, is_platform_admin: bool, tenants: Vec<MeTenant>, teams: Vec<MeTeam> }
pub struct MeUser { id, username: String, display_name: String }
pub struct MeTenant { id, name, role_code, role_name: String, perms: Vec<String> }
pub struct MeTeam { id, tenant_id, tenant_name, name, role_code, role_name: String, perms: Vec<String> }
pub struct TenantDto { id, name, created_at: String }
pub struct TeamDto { id, tenant_id, name, created_at, archived_at: Option<String> }
pub struct MemberDto { user_id, username: Option<String>, display_name, role_id, role_code, role_name, joined_at }
pub struct RoleDto { id, code, name, scope: i32, builtin: bool, menu_perms: Vec<String>, resource_perms: Vec<String> }
pub struct PermItemDto { code, kind: i32, scope: String }        // "platform" | "tenant" | "team"
pub struct AccountDto { id, username: Option<String>, display_name, is_platform_admin, disabled: bool, created_at }
pub struct GrantDto { user_id, username: Option<String>, display_name, relation }
pub struct ResourceGrantBody { grants: Vec<GrantEntry> }   pub struct GrantEntry { user_id, relation }
pub struct VisibilityBody { visibility: i16 }
// SessionDto 新增：team_id: String, visibility: i32, owner_user_id: String, my_relation: String
//   my_relation ∈ "owner" | "editor" | "viewer" | "admin" | ""
```
- [x] Step 1: 测试（wire：新 DTO 的 serde camelCase 键与 ts 导出清单含全部新类型）。→ 实现 → `cargo test -p wire`；`cargo run -p wire --bin export_ts`；把 `apps/web/src/api/types/index.ts` 补导出。
- [x] Step 2: 提交 `feat(wire): 组织权限 DTO + MeDto + 协议 v7 + Org 错误码段`

### Task 4.3: http-api 上下文提取器

**Files:** Create `crates/http-api/src/context.rs`；Modify `crates/http-api/src/state.rs`、`lib.rs`（`pub mod context;`）、`middleware/audit_mw.rs`、`test_support.rs`；Test `crates/http-api/tests/context_test.rs`

**Interfaces — Produces:**
```rust
pub struct PlatformAdmin(pub AuthPrincipal);                      // impl FromRequestParts<AppState>
pub struct TenantCtx { pub principal: AuthPrincipal, pub tenant_id: Uuid, pub perms: Arc<HashSet<String>> }
pub struct TeamCtx   { pub principal: AuthPrincipal, pub team_id: Uuid, pub tenant_id: Uuid, pub perms: Arc<HashSet<String>> }
impl TenantCtx { pub fn require(&self, code: &str) -> Result<(), Response> }
impl TeamCtx   { pub fn require(&self, code: &str) -> Result<(), Response> }
/// 会话上下文：一次读会话行 → 团队权限集 → 属主 / 授权关系
pub struct SessionCtx { pub row: db_entities::sessions::Model, pub principal: AuthPrincipal,
                        pub tenant_id: Uuid, pub perms: Arc<HashSet<String>>,
                        pub relation: SessionRelation }
pub enum SessionRelation { Owner, Admin, Editor, Viewer, None }
pub async fn load_session_ctx(state: &AppState, principal: &AuthPrincipal, session_id: Uuid) -> AppResult<SessionCtx>;
impl SessionCtx { pub fn can_read(&self) -> bool; pub fn can_write(&self) -> bool; pub fn can_share(&self) -> bool }
/// 审计作用域单元格：中间件插入，提取器写入，中间件在处理器返回后读取
#[derive(Clone)] pub struct AuditScopeCell(std::sync::Arc<std::sync::Mutex<Option<Uuid>>>);
impl AuditScopeCell { pub fn set_tenant(&self, tenant: Uuid); pub fn tenant(&self) -> Option<Uuid> }
pub async fn can_use_resource(state: &AppState, ctx: &TeamCtx, r#type: ResourceType, action: ResourceAction, id: Uuid) -> AppResult<()>;
pub enum ResourceType { Provider, Skill, McpServer }   pub enum ResourceAction { Read, Use, Update, Delete, Share }
```
- [x] Step 1: 测试 `team_ctx_404_for_non_member`、`team_ctx_403_when_missing_code`、`tenant_ctx_404_for_non_member`、`platform_admin_403_for_normal_user`、`session_ctx_relations`（owner / admin / editor / viewer / outsider 的读写布尔）、`audit_mw_records_team_tenant`。
- [x] Step 2 → 3 → 4：实现 → 通过 → 提交 `feat(http-api): 平台/租户/团队/会话上下文提取器 + 审计作用域单元格`

### Task 4.4: 路由切换

**Files:**
- Create: `crates/http-api/src/routes/platform.rs`、`tenant.rs`、`team.rs`、`sharing.rs`
- Modify: `routes/mod.rs`、`auth.rs`（login 去 `resolve_default_tenant`；`me` 返回 `MeDto`；配对拆分）、`sessions.rs`（list/create 迁到 team；其余经 `SessionCtx`）、`run.rs`、`goals.rs`、`subagents.rs`、`uploads.rs`、`providers.rs`、`mcp_servers.rs`、`skills.rs`、`rules.rs`、`schedules.rs`、`audit_logs.rs`、`lib.rs`
- Delete: `routes/admin.rs`
- Test: `crates/http-api/tests/org_routes_test.rs` + 更新既有 `http_admin_test.rs`、`http_flow_test.rs`、`schedules_route_test.rs`、`skills_route_test.rs`、`routing_test.rs`、`run_stream_test.rs`、`approve_resume_replay_test.rs`、`approvals_route_test.rs`、`subagents_route_test.rs`、`goals_route_test.rs`、`events_stream_test.rs`、`tests/common/mod.rs`

**路由表（spec §5）:** 见 spec；全部旧路径删除。处理器规则：
- 平台 / 租户 / 团队处理器签名统一 `State<AppState>` + 对应提取器 + `Path<...>` + `Json<Body>`；先 `ctx.require(CODE)?`。
- 会话族处理器先 `load_session_ctx`，再按 `can_read()` / `can_write()` 判定；`agent.run(tenant, team, owner, session, …)`。
- `GET /api/auth/me`：`authz` 的 `tenant_access` / `team_access` 汇总。
- `test_support::minimal_state()` 返回 `TestOrg { state, tenant, team, user, admin_user }`；新增 `add_user(username, role_code)`、`login(username)` 帮助函数。

- [x] Step 1: 写 `org_routes_test.rs`：`platform_endpoints_require_platform_admin`、`tenant_create_is_atomic_with_first_admin`、`tenant_member_add_creates_account_when_missing`、`team_member_add_rejects_non_tenant_member`（4705）、`role_crud_and_builtin_protection`（4702）、`last_tenant_admin_protected`（4701）、`outsider_gets_404_on_team_endpoints`、`member_without_code_gets_403`、`provider_visibility_and_grants_matrix`（团队可见 / 私有 + viewer / editor / 属主 / `provider:manage` 逐格）、`session_list_follows_grants`、`me_returns_merged_team_perms`、`old_paths_are_gone`（`/api/providers`、`/api/users`、`/api/org-units` → 404）。
- [x] Step 2 → 3：实现并迁移既有测试 → `cargo test -p http-api` 至绿。
- [x] Step 4: 提交 `feat(http-api): 路由按平台/租户/团队重排——上下文提取器收口、会话归团队、共享端点、/auth/me`

### Task 4.5: 装配与 admin-cli

**Files:** Modify `crates/server-core/src/lib.rs`（去 `default_tenant`；`approval_gate = ApprovalGateImpl::new(db)`；`AdkAuditBridge::new(audit_impl, Uuid::nil())`；`WebFetchBridge::new(resolver)`；`AppState.inner` 增 `org: Arc<authz::OrgService>`）、`crates/http-api/src/state.rs`、`bins/admin-cli/src/{main,lib}.rs`；Test `crates/server-core/tests/{serve,blackbox_boot,skill_assembly}_test.rs`、`bins/admin-cli/tests/cli_test.rs`

**bootstrap 语义:** `admin-cli bootstrap --username --password`：无平台管理员时 → 事务内 `auth.create_account_on(…, is_platform_admin=true)` + `org.init_tenant_on(conn, "default", Some((user, user)))`；已有则不动。`user add|list|passwd|enable|disable` 全局语义；`mcp import --team <uuid>`。桌面配对：`consume_pairing_code` → `first_active_user()`；为空则同 bootstrap（租户 `local`、用户 `local-user`、随机口令）；`issue_for_user`。

- [x] Step 1 → 2 → 3：测试 `bootstrap_creates_platform_admin_with_memberships`（幂等二次运行不重复）、`pairing_first_run_bootstraps_local_org`、`serve_has_no_default_tenant_dependency` → 实现 → `cargo test -p server-core -p admin-cli -p http-api` 至绿 → 提交 `feat(server-core): 装配去默认租户 + admin-cli bootstrap 建默认团队与成员关系`

---

## Stage 5：前端

### Task 5.1: 类型、client、me 状态、菜单注册表、守卫、切换器

**Files:** Create `apps/web/src/auth/meStore.ts`、`MeContext.tsx`、`RequirePerm.tsx`、`apps/web/src/menus.ts`、`apps/web/src/components/ContextSwitcher.tsx`、`apps/web/src/components/ui.tsx`；Modify `router.tsx`、`main.tsx`、`components/AppSidebar.tsx`、`api/client.ts`、`api/types/index.ts`；Test `apps/web/src/__tests__/menus.test.ts`、`meStore.test.ts`

**Interfaces — Produces:**
```ts
export type Me = MeDto;
export function useMe(): { me: Me | null; loading: boolean; refresh(): Promise<void> };
export function usePerm(): {
  currentTenant: MeTenant | null; currentTeam: MeTeam | null;
  setTenant(id: string): void; setTeam(id: string): void;
  can(code: string, scope: 'platform' | 'tenant' | 'team'): boolean;
  teamPerms: ReadonlySet<string>; tenantPerms: ReadonlySet<string>;
};
export interface MenuNode { key: string; label: string; path?: string; perm: string;
  scope: 'platform' | 'tenant' | 'team'; children?: MenuNode[] }
export const MENUS: MenuNode[];
export function visibleMenus(me: Me | null, tenantId: string | null, teamId: string | null): MenuNode[];
export function RequirePerm(props: { code: string; scope: 'platform' | 'tenant' | 'team'; children: React.ReactNode }): React.ReactElement | null;
// client.ts 新增：getMe, listTenants, createTenant, listAccounts, createAccount, updateAccount,
//   listTeams, createTeam, updateTeam, listTenantMembers, addTenantMember, updateTenantMemberRole,
//   removeTenantMember, listRoles, createRole, updateRole, deleteRole, listTeamMembers, addTeamMember,
//   updateTeamMemberRole, removeTeamMember, getPermTree
```
- [x] Step 1: 测试 `visible_menus_follow_perm_codes`（平台 / 租户 / 团队三域 × 有无码 × 无上下文）、`current_team_follows_tenant_switch`。
- [x] Step 2 → 3：实现 → `pnpm test`、`pnpm lint`、`pnpm build` 至绿 → 提交 `feat(web): me 上下文、租户/团队切换器、菜单注册表与权限守卫`

### Task 5.2: 六个管理页面 + 会话侧连带

**Files:** Create 六个页面；Modify `router.tsx`（路由表见 spec §7）、`components/AppSidebar.tsx`（会话列表与新建走 `/api/teams/{team_id}/sessions`）、`pages/ChatPage.tsx`、`pages/SessionSettingsPage.tsx`（`GET /api/teams/{team_id}/models`）、`pages/HomePage.tsx`（无团队空态）

- [x] Step 1: 页面渲染测试（每页一个：加载列表渲染、提交调用对应 client 方法）。
- [x] Step 2 → 3：实现 → `pnpm test`、`pnpm lint`、`pnpm build` 至绿 → 提交 `feat(web): 平台/租户/团队管理页面 + 侧栏按团队列会话`

---

## Stage 6：收尾

### Task 6.1: 全量验证与文档

- [x] Step 1: `cargo fmt --all`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`pnpm -C apps/web test`、`lint`、`build`。全部为绿。
- [x] Step 2: 总体设计 `docs/superpowers/specs/2026-11-22-adk-agent-design.md` §0.1 决策表追加 D10 指向本 spec；§4.1 权限码行加一句「以 A1 spec §3.1 为准」。
- [x] Step 3: 提交 `docs: 总体设计登记 D10（组织与权限模型以 A1 spec 为准）`。
- [x] Step 4: 向用户汇报：分支、完成项、未完成项、测试结果；**不合并、不推送**。
