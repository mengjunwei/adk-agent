//! 组织与权限基座迁移（spec：docs/superpowers/specs/2026-12-12-org-rbac-foundation-design.md
//! §2 数据模型、§8.1 存量迁移）。同一个迁移文件分两部分落地：
//! - 第一部分：`teams` / `tenant_members` / `team_members` 三张新表；`roles` / `perm_items`
//!   加列；供应商 / MCP / skill / 会话四张表挂团队；权限目录与内置角色播种；存量成员
//!   关系回填。
//! - 第二部分（users 全局化）随后追加在本文件的 `up` 里。
//!
//! # SQLite 的两个坑
//! - sqlx 的 SQLite 连接默认 `foreign_keys=ON`，`DROP TABLE` 被引用的父表会触发子表
//!   级联删除。四张资源表要加 `NOT NULL team_id` + 外键必须重建，所以重建放在**同一段
//!   多语句脚本**里：关外键 → 建 `_new` 表 → 搬数据（新列在搬数据时直接回填）→ 删旧表
//!   → 改名 → 开回外键。sea-orm-migration 在 SQLite 上默认不开事务跑迁移，同一段脚本
//!   走同一连接，PRAGMA 才对得上（拆开逐条执行会命中连接池的 schema 快照滞后）。
//! - `users` 被 8 处外键引用，不能重建——第二部分用 `DROP COLUMN`。
//!
//! # 回滚
//! 单向迁移：`down` 只删两张成员表与 `teams`，不还原其余结构。空库上回滚链仍可执行；
//! 库里有数据时 `DROP TABLE teams` 会因资源表的外键显式失败——回滚只回代码不回数据
//! （仓库既有先例）。
use sea_orm::{DbBackend, Statement};
use sea_orm_migration::prelude::*;
use sea_query::SqliteQueryBuilder;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// 每个租户的默认团队名（资源永远有处可放）。
pub const DEFAULT_TEAM_NAME: &str = "默认团队";

// ---------- 权限目录与内置角色字面量 ----------
// db-migration 是 L1，不依赖 authz；与 `auth::authz::perms::CATALOG` 的一致性由 authz 侧
// 测试比对。kind：1 菜单 2 资源；scope：1 租户级 2 团队级。

const MENU_CODES: &[&str] = &[
    "menu:platform",
    "menu:tenants",
    "menu:accounts",
    "menu:tenant",
    "menu:teams",
    "menu:tenant_members",
    "menu:roles",
    "menu:sessions",
    "menu:team",
    "menu:team_members",
];

const PLATFORM_RESOURCE_CODES: &[&str] = &["tenant:manage", "user:manage"];

const TENANT_RESOURCE_CODES: &[&str] = &[
    "team:manage",
    "member:manage",
    "role:manage",
    "audit:read",
    "rules:manage",
    "scheduler:manage",
];

const TEAM_RESOURCE_CODES: &[&str] = &[
    "team:manage_members",
    "provider:read",
    "provider:use",
    "provider:manage",
    "skill:read",
    "skill:use",
    "skill:manage",
    "mcp:read",
    "mcp:use",
    "mcp:manage",
    "session:create",
    "session:manage_any",
];

/// 内置角色：(code, 显示名, scope, 权限码)（spec §3.2）。
const BUILTIN_ROLES: &[(&str, &str, i16, &[&str])] = &[
    (
        "tenant_admin",
        "租户管理员",
        1,
        &[
            "team:manage",
            "member:manage",
            "role:manage",
            "audit:read",
            "rules:manage",
            "scheduler:manage",
            "team:manage_members",
            "provider:read",
            "provider:use",
            "provider:manage",
            "skill:read",
            "skill:use",
            "skill:manage",
            "mcp:read",
            "mcp:use",
            "mcp:manage",
            "session:create",
            "session:manage_any",
            "menu:tenant",
            "menu:teams",
            "menu:tenant_members",
            "menu:roles",
            "menu:sessions",
            "menu:team",
            "menu:team_members",
        ],
    ),
    ("tenant_member", "租户成员", 1, &[]),
    (
        "team_admin",
        "团队管理员",
        2,
        &[
            "team:manage_members",
            "provider:read",
            "provider:use",
            "provider:manage",
            "skill:read",
            "skill:use",
            "skill:manage",
            "mcp:read",
            "mcp:use",
            "mcp:manage",
            "session:create",
            "session:manage_any",
            "menu:sessions",
            "menu:team",
            "menu:team_members",
        ],
    ),
    (
        "team_member",
        "团队成员",
        2,
        &[
            "session:create",
            "provider:read",
            "provider:use",
            "skill:read",
            "skill:use",
            "mcp:read",
            "mcp:use",
            "menu:sessions",
        ],
    ),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        let d = Dialect(backend);
        let sqlite = backend == DbBackend::Sqlite;

        // ① roles / perm_items 加列（带常量默认值，三方言同一生成器）
        for stmt in alter_roles(backend) {
            manager.exec_stmt(stmt).await?;
        }
        manager.exec_stmt(alter_perm_items()).await?;

        // ② 新表
        manager.exec_stmt(create_teams()).await?;
        manager.exec_stmt(create_tenant_members()).await?;
        manager.exec_stmt(create_team_members()).await?;

        // ③ 权限目录种子（先于内置角色：角色权限码由应用层对照本表校验）
        exec(manager, seed_perm_items(&d)).await?;

        // ④ 默认团队：每个有用户的租户一个（团队需要 created_by；无用户的租户也没有资源）
        exec(manager, seed_default_teams(&d)).await?;

        // ⑤ 资源表挂团队：SQLite 关外键重建（新列在搬数据时回填），PG / MySQL 先加可空列
        if sqlite {
            rebuild_resource_tables_sqlite(manager).await?;
        } else {
            for stmt in add_team_columns() {
                manager.exec_stmt(stmt).await?;
            }
        }

        // ⑥ 回填：PG / MySQL 的 team_id / owner；三方言的内置角色、成员关系、授权关系改名
        exec(manager, backfill(&d, sqlite)).await?;

        // ⑦ PG / MySQL：收紧 NOT NULL + 外键；唯一键换到团队；列表索引改以 team_id 前导
        for stmt in tighten_not_null(backend) {
            manager.exec_stmt(stmt).await?;
        }
        for stmt in team_foreign_keys(backend) {
            manager.exec_stmt(stmt).await?;
        }
        for sql in drop_old_unique_keys(backend) {
            exec(manager, sql).await?;
        }
        for stmt in create_team_unique_keys(backend) {
            manager.exec_stmt(stmt).await?;
        }
        for stmt in drop_old_list_indexes() {
            manager.exec_stmt(stmt).await?;
        }
        for stmt in create_team_list_indexes() {
            manager.exec_stmt(stmt).await?;
        }

        // ⑧ users 全局化（组织基座 Task 4.1）：唯一键去租户前导、删 tenant_id、
        //    is_admin 改名 is_platform_admin（成员关系回填在 ⑥——is_admin 读取
        //    先于本段）、disabled_at 停用列；旧 org 域三表删除
        exec(manager, globalize_users(backend)).await?;
        for table in ["user_roles", "org_unit_members", "org_units"] {
            manager
                .exec_stmt(
                    Table::drop()
                        .table(Alias::new(table))
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 单向迁移（模块注释「回滚」段）：只删本迁移新建的组织表；库内有数据时
        // DROP TABLE teams 会因资源表外键显式失败，不静默。
        for table in ["tenant_members", "team_members"] {
            manager
                .exec_stmt(
                    Table::drop()
                        .table(Alias::new(table))
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        manager
            .exec_stmt(
                Table::drop()
                    .table(Alias::new("teams"))
                    .if_exists()
                    .cascade()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}

// ---------- users 全局化（组织基座 Task 4.1） ----------

/// users 表全局化三方言脚本：唯一键 `uq_users_tenant_username` →
/// `uq_users_username`（username 可空——软删置 NULL 的 nullable-unique 语义
/// 不变，仅去租户前导）；`tenant_id` 列删除（SQLite 3.35+ DROP COLUMN）；
/// `is_admin` 改名 `is_platform_admin`（值语义平移）；新增 `disabled_at`
/// （可空，停用即 401 的判定列）。
fn globalize_users(backend: DbBackend) -> String {
    match backend {
        // SQLite：init 生成的唯一键是**表内 CONSTRAINT**（非独立索引），DROP
        // COLUMN 撞约束必败——走单段重建脚本（资源表同款手法：FK OFF → 建
        // users_new（目标形态逐列复刻）→ 搬数据（is_admin 平移改名）→ DROP 旧表
        // → RENAME → 重建唯一索引 → foreign_key_check → FK ON；子表 FK 按表名
        // 解析，RENAME 回原名后引用重新有效）
        DbBackend::Sqlite => [
            "PRAGMA foreign_keys=OFF",
            "CREATE TABLE users_new ( \"id\" uuid_text NOT NULL PRIMARY KEY, \"username\" varchar(64), \"deleted_username\" varchar(64), \"password_hash\" varchar(256) NOT NULL, \"display_name\" varchar(128) NOT NULL, \"is_platform_admin\" boolean NOT NULL DEFAULT FALSE, \"created_at\" timestamp_with_timezone_text NOT NULL, \"deleted_at\" timestamp_with_timezone_text, \"disabled_at\" timestamp_with_timezone_text )",
            "INSERT INTO users_new (\"id\", \"username\", \"deleted_username\", \"password_hash\", \"display_name\", \"is_platform_admin\", \"created_at\", \"deleted_at\") SELECT \"id\", \"username\", \"deleted_username\", \"password_hash\", \"display_name\", \"is_admin\", \"created_at\", \"deleted_at\" FROM \"users\"",
            "DROP TABLE users",
            "ALTER TABLE users_new RENAME TO users",
            "CREATE UNIQUE INDEX uq_users_username ON users(\"username\")",
            "PRAGMA foreign_key_check",
            "PRAGMA foreign_keys=ON",
        ]
        .join(";"),
        DbBackend::Postgres => [
            // 返工对照（WSL 集成测试发现 #4 同款）：init 表内 `.unique()` 在 PG 落
            // UNIQUE CONSTRAINT——DROP INDEX 被依赖拒绝，改 DROP CONSTRAINT（见
            // drop_old_unique_keys 返工注释）
            "ALTER TABLE users DROP CONSTRAINT IF EXISTS uq_users_tenant_username",
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_users_username ON users(username)",
            "ALTER TABLE users DROP COLUMN tenant_id",
            "ALTER TABLE users RENAME COLUMN is_admin TO is_platform_admin",
            "ALTER TABLE users ADD COLUMN disabled_at timestamptz",
        ]
        .join(";"),
        _ => [
            "ALTER TABLE users DROP INDEX uq_users_tenant_username",
            "ALTER TABLE users ADD UNIQUE INDEX uq_users_username (username)",
            "ALTER TABLE users DROP COLUMN tenant_id",
            "ALTER TABLE users RENAME COLUMN is_admin TO is_platform_admin",
            "ALTER TABLE users ADD COLUMN disabled_at TIMESTAMP NULL",
        ]
        .join(";"),
    }
}

// ---------- 方言差异 ----------

/// 三方言的少量差异收口：主键生成、当前时间。
struct Dialect(DbBackend);

impl Dialect {
    /// 行级唯一主键：SQLite 取 16 字节随机 blob（实体按二进制解码），其余取 UUID。
    fn new_id(&self) -> &'static str {
        match self.0 {
            DbBackend::Sqlite => "randomblob(16)",
            DbBackend::Postgres => "gen_random_uuid()",
            _ => "UUID_TO_BIN(UUID())",
        }
    }

    fn now(&self) -> &'static str {
        match self.0 {
            DbBackend::Sqlite => "strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            DbBackend::Postgres => "now()",
            _ => "UTC_TIMESTAMP()",
        }
    }
}

async fn exec(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
}

// ---------- 小构件 ----------

fn col(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name))
}

fn visibility_col(default: i16) -> ColumnDef {
    ColumnDef::new(Alias::new("visibility"))
        .small_integer()
        .not_null()
        .default(default)
        .check(Expr::col(Alias::new("visibility")).between(1, 2))
        .to_owned()
}

/// 到 `teams` / `users` / `roles` / `tenants` 主键的外键（被引用列恒为 `id`）。
fn fk(
    name: &str,
    from_table: &str,
    from_col: &str,
    to_table: &str,
    action: ForeignKeyAction,
) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .name(name)
        .from(Alias::new(from_table), Alias::new(from_col))
        .to(Alias::new(to_table), Alias::new("id"))
        .on_delete(action)
        .to_owned()
}

fn unique_on(table: &str, name: &str) -> IndexCreateStatement {
    Index::create()
        .name(name)
        .table(Alias::new(table))
        .col(Alias::new("team_id"))
        .col(Alias::new("slug"))
        .unique()
        .to_owned()
}

// ---------- ① roles / perm_items 加列 ----------

fn alter_roles(backend: DbBackend) -> Vec<TableAlterStatement> {
    // SQLite 的 ADD COLUMN 默认值必须是常量；其余方言取当前时间
    let created_at_default = match backend {
        DbBackend::Sqlite => Expr::val("2026-12-12T00:00:00Z"),
        _ => Expr::cust("CURRENT_TIMESTAMP"),
    };
    let table = Alias::new("roles");
    vec![
        Table::alter()
            .table(table.clone())
            .add_column(col("name").string_len(128).not_null().default(""))
            .to_owned(),
        Table::alter()
            .table(table.clone())
            .add_column(
                ColumnDef::new(Alias::new("scope"))
                    .small_integer()
                    .not_null()
                    .default(1)
                    .check(Expr::col(Alias::new("scope")).between(1, 2)),
            )
            .to_owned(),
        Table::alter()
            .table(table.clone())
            .add_column(col("builtin").boolean().not_null().default(false))
            .to_owned(),
        Table::alter()
            .table(table)
            .add_column(
                ColumnDef::new(Alias::new("created_at"))
                    .timestamp_with_time_zone()
                    .not_null()
                    .default(created_at_default),
            )
            .to_owned(),
    ]
}

fn alter_perm_items() -> TableAlterStatement {
    Table::alter()
        .table("perm_items")
        .add_column(
            ColumnDef::new(Alias::new("kind"))
                .small_integer()
                .not_null()
                .default(2)
                .check(Expr::col(Alias::new("kind")).between(1, 2)),
        )
        .to_owned()
}

// ---------- ② 新表 ----------

fn create_teams() -> TableCreateStatement {
    Table::create()
        .table(Alias::new("teams"))
        .if_not_exists()
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("name").string_len(128).not_null())
        .col(col("created_by").uuid().not_null())
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .col(col("archived_at").timestamp_with_time_zone())
        .foreign_key(&mut fk(
            "fk_teams_tenant",
            "teams",
            "tenant_id",
            "tenants",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_teams_creator",
            "teams",
            "created_by",
            "users",
            ForeignKeyAction::Restrict,
        ))
        .index(
            Index::create()
                .name("uq_teams_tenant_name")
                .table(Alias::new("teams"))
                .col(Alias::new("tenant_id"))
                .col(Alias::new("name"))
                .unique(),
        )
        .to_owned()
}

fn create_tenant_members() -> TableCreateStatement {
    Table::create()
        .table(Alias::new("tenant_members"))
        .if_not_exists()
        .col(col("tenant_id").uuid().not_null())
        .col(col("user_id").uuid().not_null())
        .col(col("role_id").uuid().not_null())
        .col(col("created_by").uuid().not_null())
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .primary_key(
            Index::create()
                .col(Alias::new("tenant_id"))
                .col(Alias::new("user_id")),
        )
        .foreign_key(&mut fk(
            "fk_tenant_members_tenant",
            "tenant_members",
            "tenant_id",
            "tenants",
            ForeignKeyAction::Cascade,
        ))
        .foreign_key(&mut fk(
            "fk_tenant_members_user",
            "tenant_members",
            "user_id",
            "users",
            ForeignKeyAction::Cascade,
        ))
        .foreign_key(&mut fk(
            "fk_tenant_members_role",
            "tenant_members",
            "role_id",
            "roles",
            ForeignKeyAction::Restrict,
        ))
        .to_owned()
}

fn create_team_members() -> TableCreateStatement {
    Table::create()
        .table(Alias::new("team_members"))
        .if_not_exists()
        .col(col("team_id").uuid().not_null())
        .col(col("user_id").uuid().not_null())
        .col(col("role_id").uuid().not_null())
        .col(col("created_by").uuid().not_null())
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .primary_key(
            Index::create()
                .col(Alias::new("team_id"))
                .col(Alias::new("user_id")),
        )
        .foreign_key(&mut fk(
            "fk_team_members_team",
            "team_members",
            "team_id",
            "teams",
            ForeignKeyAction::Cascade,
        ))
        .foreign_key(&mut fk(
            "fk_team_members_user",
            "team_members",
            "user_id",
            "users",
            ForeignKeyAction::Cascade,
        ))
        .foreign_key(&mut fk(
            "fk_team_members_role",
            "team_members",
            "role_id",
            "roles",
            ForeignKeyAction::Restrict,
        ))
        .to_owned()
}

// ---------- ③ 权限目录种子 ----------

fn seed_perm_items(d: &Dialect) -> String {
    let mut sql = String::new();
    // 既有行按码前缀回填 kind；`org:manage` 已拆成三个码，连同角色绑定一并移除。
    // 三方言幂等：NOT EXISTS 守卫。
    sql.push_str("UPDATE perm_items SET kind = 1 WHERE code LIKE 'menu:%';");
    sql.push_str("DELETE FROM role_permissions WHERE perm_code = 'org:manage';");
    sql.push_str("DELETE FROM perm_items WHERE code = 'org:manage';");
    let mut seed = |codes: &[&str], kind: i16| {
        for code in codes {
            sql.push_str(&format!(
                "INSERT INTO perm_items (id, code, kind) SELECT {id}, '{code}', {kind} \
                 WHERE NOT EXISTS (SELECT 1 FROM perm_items WHERE code = '{code}');",
                id = d.new_id(),
            ));
        }
    };
    seed(MENU_CODES, 1);
    seed(PLATFORM_RESOURCE_CODES, 2);
    seed(TENANT_RESOURCE_CODES, 2);
    seed(TEAM_RESOURCE_CODES, 2);
    sql
}

// ---------- ④ 默认团队 ----------

/// 每个有用户的租户建一个默认团队；`created_by` 取该租户原来的管理员，没有则任取一个用户。
fn seed_default_teams(d: &Dialect) -> String {
    let owner = "(SELECT u.id FROM users u WHERE u.tenant_id = t.id ORDER BY u.is_admin DESC, u.created_at LIMIT 1)";
    format!(
        "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
         SELECT {id}, t.id, '{name}', {owner}, {now} FROM tenants t \
         WHERE EXISTS (SELECT 1 FROM users u WHERE u.tenant_id = t.id) \
         AND NOT EXISTS (SELECT 1 FROM teams g WHERE g.tenant_id = t.id AND g.name = '{name}');",
        id = d.new_id(),
        name = DEFAULT_TEAM_NAME,
        now = d.now(),
    )
}

// ---------- ⑤ 资源表挂团队 ----------

/// 资源表清单：(表名, 是否新增 owner_user_id)。可见性默认值：会话私有（2），其余团队（1）。
const RESOURCE_TABLES: &[(&str, bool)] = &[
    ("sessions", false),
    ("llm_providers", true),
    ("mcp_servers", true),
    ("skills", true),
];

/// 租户的默认团队 id（`t` 是资源表别名）。
const TEAM_OF_ROW: &str =
    "(SELECT g.id FROM teams g WHERE g.tenant_id = t.tenant_id AND g.name = '默认团队')";

/// 租户的属主候选人（`t` 是资源表别名）：原来的管理员优先，否则任取一个用户。
const OWNER_OF_TENANT: &str = "(SELECT u.id FROM users u WHERE u.tenant_id = t.tenant_id ORDER BY u.is_admin DESC, u.created_at LIMIT 1)";

/// PG / MySQL：先加可空的 `team_id`、带默认值的 `visibility`、可空的 `owner_user_id`。
fn add_team_columns() -> Vec<TableAlterStatement> {
    let mut out = Vec::new();
    for &(table, with_owner) in RESOURCE_TABLES {
        out.push(
            Table::alter()
                .table(table)
                .add_column(col("team_id").uuid())
                .to_owned(),
        );
        out.push(
            Table::alter()
                .table(table)
                .add_column(visibility_col(if table == "sessions" { 2 } else { 1 }))
                .to_owned(),
        );
        if with_owner {
            out.push(
                Table::alter()
                    .table(table)
                    .add_column(col("owner_user_id").uuid())
                    .to_owned(),
            );
        }
    }
    out
}

/// 一张待重建表的全部信息。
struct Rebuild {
    table: &'static str,
    /// 新表 DDL（表名已是 `{table}_new`）
    create: TableCreateStatement,
    /// 旧列清单（搬数据原样复制）
    old_cols: &'static str,
    /// 追加的新列名
    extra_cols: &'static str,
    /// 与 `extra_cols` 一一对应的 SELECT 表达式
    extra_values: String,
}

fn rebuilds() -> Vec<Rebuild> {
    let owned = format!("{TEAM_OF_ROW}, 1, {OWNER_OF_TENANT}");
    vec![
        Rebuild {
            table: "sessions",
            create: create_sessions_scoped("sessions_new"),
            old_cols: "id, tenant_id, owner_user_id, title, model_id, settings, source, \
                       fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, archived_at",
            extra_cols: "team_id, visibility",
            extra_values: format!("{TEAM_OF_ROW}, 2"),
        },
        Rebuild {
            table: "llm_providers",
            create: create_llm_providers_scoped("llm_providers_new"),
            old_cols: "id, tenant_id, name, protocol, base_url, api_key_enc, key_suffix, enabled",
            extra_cols: "team_id, visibility, owner_user_id",
            extra_values: owned.clone(),
        },
        Rebuild {
            table: "mcp_servers",
            create: create_mcp_servers_scoped("mcp_servers_new"),
            old_cols: "id, tenant_id, slug, transport, command, args, env_enc, env_mask, \
                       base_url, headers_enc, headers_mask, enabled",
            extra_cols: "team_id, visibility, owner_user_id",
            extra_values: owned.clone(),
        },
        Rebuild {
            table: "skills",
            create: create_skills_scoped("skills_new"),
            old_cols: "id, tenant_id, slug, version, description, tags, allowed_tools, refs, \
                       trigger_only, content, builtin, enabled, created_at, updated_at",
            extra_cols: "team_id, visibility, owner_user_id",
            extra_values: owned,
        },
    ]
}

/// 四张资源表的 SQLite 重建（模块注释「SQLite 的两个坑」）：同一段脚本内完成，
/// 结束后校验外键完整性。
async fn rebuild_resource_tables_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let mut script = String::from("PRAGMA foreign_keys=OFF;");
    for r in rebuilds() {
        script.push_str(&r.create.to_string(SqliteQueryBuilder));
        script.push(';');
        script.push_str(&format!(
            "INSERT INTO {t}_new ({old}, {extra}) SELECT {old}, {values} FROM {t} t;",
            t = r.table,
            old = r.old_cols,
            extra = r.extra_cols,
            values = r.extra_values,
        ));
        script.push_str(&format!("DROP TABLE {t};", t = r.table));
        script.push_str(&format!("ALTER TABLE {t}_new RENAME TO {t};", t = r.table));
    }
    script.push_str("PRAGMA foreign_keys=ON;");
    exec(manager, script).await?;

    // 外键完整性：重建后的任何悬空引用都在此显式失败（好过带着坏数据启动）
    let broken = manager
        .get_connection()
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await?;
    if !broken.is_empty() {
        return Err(DbErr::Custom(format!(
            "org_rbac 迁移：资源表重建后外键校验失败（{} 行违例）",
            broken.len()
        )));
    }
    Ok(())
}

// ---------- ⑥ 回填 ----------

/// 角色码按原 `is_admin` 二分：管理员进管理角色，其他人进普通成员角色（`u` 是 users 别名）。
fn role_by_admin(admin_role: &str, member_role: &str) -> String {
    format!(
        "(SELECT r.id FROM roles r WHERE r.tenant_id = u.tenant_id \
         AND r.code = CASE WHEN u.is_admin THEN '{admin_role}' ELSE '{member_role}' END)"
    )
}

fn backfill(d: &Dialect, sqlite: bool) -> String {
    let mut sql = String::new();
    // PG / MySQL：team_id 与 owner 回填（SQLite 已在重建语句的搬数据里完成）
    if !sqlite {
        for &(table, with_owner) in RESOURCE_TABLES {
            sql.push_str(&format!(
                "UPDATE {table} t SET team_id = {team} WHERE t.team_id IS NULL;",
                team = TEAM_OF_ROW,
            ));
            if with_owner {
                sql.push_str(&format!(
                    "UPDATE {table} t SET owner_user_id = {owner} WHERE t.owner_user_id IS NULL;",
                    owner = OWNER_OF_TENANT,
                ));
            }
        }
    }
    // 既有角色的显示名；旧 superadmin 角色连同绑定删除（role_permissions / user_roles 级联）
    sql.push_str("UPDATE roles SET name = code WHERE name = '';");
    sql.push_str("DELETE FROM roles WHERE code = 'superadmin' AND builtin = FALSE;");
    // 内置角色：每个租户四份 + 权限集
    for (code, name, scope, perms) in BUILTIN_ROLES {
        sql.push_str(&format!(
            "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
             SELECT {id}, t.id, '{code}', '{name}', {scope}, TRUE, {now} FROM tenants t \
             WHERE NOT EXISTS (SELECT 1 FROM roles r WHERE r.tenant_id = t.id AND r.code = '{code}');",
            id = d.new_id(),
            now = d.now(),
        ));
        for perm in *perms {
            sql.push_str(&format!(
                "INSERT INTO role_permissions (role_id, perm_code) SELECT r.id, '{perm}' FROM roles r \
                 WHERE r.builtin = TRUE AND r.code = '{code}' \
                 AND NOT EXISTS (SELECT 1 FROM role_permissions rp WHERE rp.role_id = r.id AND rp.perm_code = '{perm}');",
            ));
        }
    }
    // 成员关系：每个未删除用户进原租户与默认团队
    sql.push_str(&format!(
        "INSERT INTO tenant_members (tenant_id, user_id, role_id, created_by, created_at) \
         SELECT u.tenant_id, u.id, {role}, u.id, {now} FROM users u WHERE u.deleted_at IS NULL;",
        role = role_by_admin("tenant_admin", "tenant_member"),
        now = d.now(),
    ));
    sql.push_str(&format!(
        "INSERT INTO team_members (team_id, user_id, role_id, created_by, created_at) \
         SELECT g.id, u.id, {role}, u.id, {now} FROM users u \
         JOIN teams g ON g.tenant_id = u.tenant_id AND g.name = '{name}' \
         WHERE u.deleted_at IS NULL;",
        role = role_by_admin("team_admin", "team_member"),
        name = DEFAULT_TEAM_NAME,
        now = d.now(),
    ));
    // 授权关系改名
    sql.push_str("UPDATE grants SET relation = 'viewer' WHERE relation = 'reader';");
    sql
}

// ---------- ⑦ 收紧与索引 ----------

/// PG / MySQL：`team_id`（及 `owner_user_id`）收紧 NOT NULL。SQLite 的新表 DDL 已带 NOT NULL。
fn tighten_not_null(backend: DbBackend) -> Vec<TableAlterStatement> {
    let mut out = Vec::new();
    if backend == DbBackend::Sqlite {
        return out;
    }
    for &(table, with_owner) in RESOURCE_TABLES {
        out.push(
            Table::alter()
                .table(table)
                .modify_column(col("team_id").uuid().not_null())
                .to_owned(),
        );
        if with_owner {
            out.push(
                Table::alter()
                    .table(table)
                    .modify_column(col("owner_user_id").uuid().not_null())
                    .to_owned(),
            );
        }
    }
    out
}

/// PG / MySQL：到 `teams` / `users` 的外键。SQLite 的外键已内联在重建的新表 DDL 里。
fn team_foreign_keys(backend: DbBackend) -> Vec<ForeignKeyCreateStatement> {
    let mut out = Vec::new();
    if backend == DbBackend::Sqlite {
        return out;
    }
    for &(table, with_owner) in RESOURCE_TABLES {
        out.push(fk(
            &format!("fk_{table}_team"),
            table,
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ));
        if with_owner {
            out.push(fk(
                &format!("fk_{table}_owner"),
                table,
                "owner_user_id",
                "users",
                ForeignKeyAction::Restrict,
            ));
        }
    }
    out
}

/// PG / MySQL：移除旧的租户前导唯一键。SQLite 上旧键随旧表消失。
///
/// 返工对照（WSL 集成测试发现 #4 迁移链 PG 缺陷）：init 的表内 `.unique()` 索引在
/// PG 落为 **UNIQUE CONSTRAINT**（附带同名索引，被约束依赖）——`DROP INDEX` 被
/// PG 拒绝（cannot drop index because other objects depend on it）。PG 分支改走
/// `ALTER TABLE ... DROP CONSTRAINT IF EXISTS`；MySQL 唯一键即索引，保持 DROP INDEX。
fn drop_old_unique_keys(backend: DbBackend) -> Vec<String> {
    match backend {
        DbBackend::Postgres => vec![
            "ALTER TABLE mcp_servers DROP CONSTRAINT IF EXISTS uq_mcp_servers_tenant_slug".into(),
            "ALTER TABLE skills DROP CONSTRAINT IF EXISTS uq_skills_tenant_slug".into(),
        ],
        // SQLite：旧键随资源表关外键重建消失（步骤⑤ rebuild），无 DROP 面
        DbBackend::Sqlite => Vec::new(),
        _ => vec![
            "ALTER TABLE mcp_servers DROP INDEX uq_mcp_servers_tenant_slug".into(),
            "ALTER TABLE skills DROP INDEX uq_skills_tenant_slug".into(),
        ],
    }
}

/// PG / MySQL：团队前导唯一键 `(team_id, slug)`。SQLite 上已内联在重建的新表 DDL 里。
fn create_team_unique_keys(backend: DbBackend) -> Vec<IndexCreateStatement> {
    if backend == DbBackend::Sqlite {
        return Vec::new();
    }
    vec![
        unique_on("mcp_servers", "uq_mcp_servers_team_slug"),
        unique_on("skills", "uq_skills_team_slug"),
    ]
}

/// 旧列表索引：sessions 的租户前导索引与 skill 的租户索引（SQLite 上已随重建消失，IF EXISTS 吸收）。
fn drop_old_list_indexes() -> Vec<IndexDropStatement> {
    vec![
        Index::drop()
            .name("idx_sessions_tenant_owner_active")
            .table(Alias::new("sessions"))
            .if_exists()
            .to_owned(),
        Index::drop()
            .name("idx_skills_tenant")
            .table(Alias::new("skills"))
            .if_exists()
            .to_owned(),
    ]
}

/// 团队前导列表索引（三方言）。
fn create_team_list_indexes() -> Vec<IndexCreateStatement> {
    vec![
        Index::create()
            .name("idx_sessions_team_owner_active")
            .table(Alias::new("sessions"))
            .col(Alias::new("team_id"))
            .col(Alias::new("owner_user_id"))
            .col((Alias::new("last_active_at"), IndexOrder::Desc))
            .to_owned(),
        Index::create()
            .name("idx_llm_providers_team")
            .table(Alias::new("llm_providers"))
            .col(Alias::new("team_id"))
            .to_owned(),
        Index::create()
            .name("idx_mcp_servers_team")
            .table(Alias::new("mcp_servers"))
            .col(Alias::new("team_id"))
            .to_owned(),
        Index::create()
            .name("idx_skills_team")
            .table(Alias::new("skills"))
            .col(Alias::new("team_id"))
            .to_owned(),
    ]
}

// ---------- 资源表新形态（SQLite 重建用；旧列逐列对齐 init / skill 迁移） ----------

fn create_sessions_scoped(table: &str) -> TableCreateStatement {
    Table::create()
        .table(Alias::new(table))
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("owner_user_id").uuid().not_null())
        .col(col("title").string_len(256))
        .col(col("model_id").uuid())
        .col(col("settings").json_binary())
        .col(
            ColumnDef::new(Alias::new("source"))
                .small_integer()
                .not_null()
                .check(Expr::col(Alias::new("source")).between(1, 3)),
        )
        .col(col("fork_session_id").uuid())
        .col(col("fork_ordinal").big_integer())
        .col(col("last_active_at").timestamp_with_time_zone().not_null())
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .col(col("updated_at").timestamp_with_time_zone().not_null())
        .col(col("archived_at").timestamp_with_time_zone())
        .col(col("team_id").uuid().not_null())
        .col(visibility_col(2))
        .foreign_key(&mut fk(
            "fk_sessions_owner",
            table,
            "owner_user_id",
            "users",
            ForeignKeyAction::Cascade,
        ))
        .foreign_key(&mut fk(
            "fk_sessions_model",
            table,
            "model_id",
            "llm_models",
            ForeignKeyAction::SetNull,
        ))
        // 自引用：指回正式表名（改名后即自引用）
        .foreign_key(&mut fk(
            "fk_sessions_fork_src",
            table,
            "fork_session_id",
            "sessions",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_sessions_team",
            table,
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ))
        .to_owned()
}

fn create_llm_providers_scoped(table: &str) -> TableCreateStatement {
    Table::create()
        .table(Alias::new(table))
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("name").string_len(128).not_null())
        .col(
            ColumnDef::new(Alias::new("protocol"))
                .small_integer()
                .not_null()
                .check(Expr::col(Alias::new("protocol")).between(1, 2)),
        )
        .col(col("base_url").string_len(512).not_null())
        .col(col("api_key_enc").blob())
        .col(col("key_suffix").string_len(8))
        .col(col("enabled").boolean().not_null().default(true))
        .col(col("team_id").uuid().not_null())
        .col(visibility_col(1))
        .col(col("owner_user_id").uuid().not_null())
        .foreign_key(&mut fk(
            "fk_llm_providers_team",
            table,
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_llm_providers_owner",
            table,
            "owner_user_id",
            "users",
            ForeignKeyAction::Restrict,
        ))
        .to_owned()
}

fn create_mcp_servers_scoped(table: &str) -> TableCreateStatement {
    Table::create()
        .table(Alias::new(table))
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("slug").string_len(64).not_null())
        .col(
            ColumnDef::new(Alias::new("transport"))
                .small_integer()
                .not_null()
                .check(Expr::col(Alias::new("transport")).between(1, 2)),
        )
        .col(col("command").string_len(512))
        .col(col("args").json_binary())
        .col(col("env_enc").blob())
        .col(col("env_mask").json_binary())
        .col(col("base_url").string_len(512))
        .col(col("headers_enc").blob())
        .col(col("headers_mask").json_binary())
        .col(col("enabled").boolean().not_null().default(true))
        .col(col("team_id").uuid().not_null())
        .col(visibility_col(1))
        .col(col("owner_user_id").uuid().not_null())
        .foreign_key(&mut fk(
            "fk_mcp_servers_team",
            table,
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_mcp_servers_owner",
            table,
            "owner_user_id",
            "users",
            ForeignKeyAction::Restrict,
        ))
        .index(&mut unique_on(table, "uq_mcp_servers_team_slug"))
        .to_owned()
}

fn create_skills_scoped(table: &str) -> TableCreateStatement {
    Table::create()
        .table(Alias::new(table))
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("slug").string_len(64).not_null())
        .col(col("version").string_len(128))
        .col(col("description").string_len(1024).not_null())
        .col(col("tags").json_binary().not_null())
        .col(col("allowed_tools").json_binary().not_null())
        .col(col("refs").json_binary().not_null())
        .col(col("trigger_only").boolean().not_null().default(false))
        .col(col("content").text().not_null())
        .col(col("builtin").boolean().not_null().default(false))
        .col(col("enabled").boolean().not_null().default(true))
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .col(col("updated_at").timestamp_with_time_zone().not_null())
        .col(col("team_id").uuid().not_null())
        .col(visibility_col(1))
        .col(col("owner_user_id").uuid().not_null())
        .foreign_key(&mut fk(
            "fk_skills_team",
            table,
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_skills_owner",
            table,
            "owner_user_id",
            "users",
            ForeignKeyAction::Restrict,
        ))
        .index(&mut unique_on(table, "uq_skills_team_slug"))
        .to_owned()
}
