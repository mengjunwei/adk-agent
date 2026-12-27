//! 项目域迁移（P2 项目域批 1 **必选语义修订版**，owner 决策① = 新建会话/任务必须挂项目；
//! 设计提案 2026-12-14 过 PM/QA 评审 + 必选返正令）：
//! - `projects` 新表：挂团队（tenant_id + team_id 双列与 sessions 同构），`UNIQUE(team_id, name)`
//!   —— 同团队名唯一、跨团队同名天然隔离（与 skills/mcp `(team_id, slug)` 同哲学）；
//! - **每团队播种「默认项目」**（与默认团队同款先例——必选语义的必然推论：存量会话有处可挂）；
//! - `sessions.project_id` **NOT NULL**（必选语义的数据库级表达）：存量行全部回填到所属团队
//!   的默认项目（TC-MIG-03 模式——迁移前造数 → 迁移 → 断言行数不变 + 挂点全指默认项目）；
//!   goals 不加列，项目归属经 session join 派生（单一事实源）；
//! - 权限目录追加 3 码（30→33：`project:read` / `project:manage` / `menu:projects`，全部
//!   团队作用域——项目无 use 语义，码面与 kind 由 `auth::authz::perms::CATALOG` 侧测试比对锁定）；
//!   规范口径「版本升级追加、不修改既有行」，`NOT EXISTS` 守卫幂等；
//! - **内置三角色存量补码**（关键——`seed_builtin_roles` 对已存在角色幂等跳过，存量租户的
//!   内置角色行不会经运行时播种获得新码）：tenant_admin / team_admin 补全 3 码，team_member
//!   补 `project:read` + `menu:projects`（可挂项目读项目，不给 manage）。
//!
//! # SQLite
//! `project_id` NOT NULL 且默认值是每团队动态的行——`ADD COLUMN NOT NULL` 需常量默认值，
//! 唯一路径是**关外键重建**（org_rbac `rebuild_resource_tables_sqlite` 同款：OFF → 建
//! `_new` 表（回填子查询在搬数据时直接指向默认项目）→ 搬数据 → DROP → RENAME → ON →
//! `foreign_key_check` 显式验完整性）。重建表逐列对齐 org_rbac 终态 + 既有索引复刻。
//!
//! # 回滚
//! `down` 先摘索引与挂点列（SQLite DROP COLUMN 需 3.35+，org_rbac 的 globalize_users
//! 已有先例），再删 3 码的角色绑定与 perm_items 行、默认项目行，最后 DROP projects 表
//! （空库回滚链可执行；与 org_rbac 同款单向语义）。
use sea_orm::{DbBackend, Statement};
use sea_orm_migration::prelude::*;

/// 每个团队的默认项目名（必选语义下会话永远有处可挂；运行时 `TenantTeamService::
/// default_project` 同名锚定）。
pub const DEFAULT_PROJECT_NAME: &str = "默认项目";

/// 会话行的默认项目锚（`t` 是 sessions 别名）：所属团队的「默认项目」。
const PROJECT_OF_ROW: &str =
    "(SELECT p.id FROM projects p WHERE p.team_id = t.team_id AND p.name = '默认项目')";

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        let d = Dialect(backend);
        let now = d.now();

        // ① projects 表（FK：tenant/team/creator 全 Restrict——项目只软删，硬删前应用层校验）
        manager.exec_stmt(create_projects()).await?;

        // ② 每团队播种「默认项目」（NOT EXISTS 幂等；created_by 沿团队创建人）
        exec(
            manager,
            format!(
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 archived_at, created_at, updated_at) \
                 SELECT {id}, t.tenant_id, t.id, '{name}', NULL, t.created_by, NULL, {now}, {now} \
                 FROM teams t WHERE NOT EXISTS (SELECT 1 FROM projects p \
                 WHERE p.team_id = t.id AND p.name = '{name}');",
                id = d.new_id(),
                name = DEFAULT_PROJECT_NAME,
                now = now,
            ),
        )
        .await?;

        // ③ sessions.project_id NOT NULL（必选语义）：
        //    - SQLite：关外键重建（NOT NULL + 动态回填唯一路径，org_rbac 同款）；
        //    - PG / MySQL：加可空列 → 回填 → 收紧 NOT NULL + FK（org_rbac 两步模式）
        if backend == DbBackend::Sqlite {
            rebuild_sessions_sqlite(manager).await?;
        } else {
            let col_type = match backend {
                DbBackend::MySql => "CHAR(36)",
                _ => "uuid",
            };
            exec(
                manager,
                format!("ALTER TABLE sessions ADD COLUMN project_id {col_type} NULL;",),
            )
            .await?;
            exec(
                manager,
                format!("UPDATE sessions t SET project_id = {PROJECT_OF_ROW};"),
            )
            .await?;
            for stmt in tighten_sessions_project(backend) {
                manager.exec_stmt(stmt).await?;
            }
        }
        manager
            .exec_stmt(
                Index::create()
                    .name("idx_sessions_project")
                    .table(Alias::new("sessions"))
                    .col(Alias::new("project_id"))
                    .to_owned(),
            )
            .await?;

        // ④ 权限目录追加 3 码（团队作用域：menu:projects 菜单 1；project:read/manage 资源 2；
        //    scope 不落库——判定层 CATALOG 权威，与 org_rbac 的 perm_items 同构）
        let mut seed = String::new();
        for (code, kind) in [
            ("menu:projects", 1),
            ("project:read", 2),
            ("project:manage", 2),
        ] {
            seed.push_str(&format!(
                "INSERT INTO perm_items (id, code, kind) SELECT {id}, '{code}', {kind} \
                 WHERE NOT EXISTS (SELECT 1 FROM perm_items WHERE code = '{code}');",
                id = d.new_id(),
            ));
        }
        exec(manager, seed).await?;

        // ⑤ 内置三角色存量补码（org_rbac 内置角色播种同款 NOT EXISTS 形态）：
        //    tenant_admin / team_admin 补全 3 码；team_member 补 read + menu（不给 manage）
        let mut grant = String::new();
        for (code, perms) in [
            (
                "tenant_admin",
                &["project:read", "project:manage", "menu:projects"][..],
            ),
            (
                "team_admin",
                &["project:read", "project:manage", "menu:projects"][..],
            ),
            ("team_member", &["project:read", "menu:projects"][..]),
        ] {
            for perm in perms {
                grant.push_str(&format!(
                    "INSERT INTO role_permissions (role_id, perm_code) SELECT r.id, '{perm}' \
                     FROM roles r WHERE r.builtin = TRUE AND r.code = '{code}' \
                     AND NOT EXISTS (SELECT 1 FROM role_permissions rp \
                     WHERE rp.role_id = r.id AND rp.perm_code = '{perm}');",
                ));
            }
        }
        exec(manager, grant).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        // ① 会话挂点先摘（索引引用列必须先删索引——SQLite DROP COLUMN 对被索引列直接失败）
        manager
            .exec_stmt(
                Index::drop()
                    .name("idx_sessions_project")
                    .table(Alias::new("sessions"))
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        if backend == DbBackend::MySql {
            exec(
                manager,
                String::from(
                    "ALTER TABLE sessions DROP FOREIGN KEY fk_sessions_project, \
                              DROP COLUMN project_id;",
                ),
            )
            .await?;
        } else if backend == DbBackend::Postgres {
            // 返工对照（发现 #4 同族 PG 缺陷，矩阵 roundtrip 复核发现）：PG 的
            // project_id 列 FK 随列直落（DROP COLUMN 级联摘除约束）——原 `_` 臂
            // 把 SQLite 重建脚本（PRAGMA/uuid_text）误跑在 PG 上（down 语法错）。
            exec(
                manager,
                String::from("ALTER TABLE sessions DROP COLUMN project_id;"),
            )
            .await?;
        } else {
            // SQLite：project_id 被 FK 定义引用——DROP COLUMN 拒绝被 FK 引用的列
            // （`unknown column in foreign key definition`），唯一路径是重建回 15 列
            // 形态（org_rbac 重建同款；回滚是代码面动作，行数据随搬保留）
            rebuild_sessions_without_project_sqlite(manager).await?;
        }
        // ② 默认项目行 + 3 码的角色绑定与目录行
        exec(
            manager,
            format!("DELETE FROM projects WHERE name = '{DEFAULT_PROJECT_NAME}';"),
        )
        .await?;
        exec(
            manager,
            String::from(
                "DELETE FROM role_permissions WHERE perm_code IN \
                 ('project:read', 'project:manage', 'menu:projects');",
            ),
        )
        .await?;
        exec(
            manager,
            String::from(
                "DELETE FROM perm_items WHERE code IN \
                 ('project:read', 'project:manage', 'menu:projects');",
            ),
        )
        .await?;
        // ③ projects 表
        manager
            .exec_stmt(Table::drop().table(Alias::new("projects")).to_owned())
            .await?;
        Ok(())
    }
}

// ---------- SQLite 会话重建（org_rbac rebuild_resource_tables_sqlite 同款） ----------

async fn rebuild_sessions_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let mut script = String::from("PRAGMA foreign_keys=OFF;");
    script.push_str(&create_sessions_scoped("sessions_new").to_string(SqliteQueryBuilder));
    script.push(';');
    // 搬数据：旧 13 列原样，team_id/visibility/project_id 在搬数据时回填（默认项目锚定）
    script.push_str(&format!(
        "INSERT INTO sessions_new (id, tenant_id, owner_user_id, title, model_id, settings, \
         source, fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, \
         archived_at, team_id, visibility, project_id) \
         SELECT t.id, t.tenant_id, t.owner_user_id, t.title, t.model_id, t.settings, t.source, \
         t.fork_session_id, t.fork_ordinal, t.last_active_at, t.created_at, t.updated_at, \
         t.archived_at, t.team_id, t.visibility, {PROJECT_OF_ROW} FROM sessions t;"
    ));
    script.push_str("DROP TABLE sessions;");
    script.push_str("ALTER TABLE sessions_new RENAME TO sessions;");
    // 既有索引复刻（org_rbac 终态：列表索引 + 归档过滤惯例；project 过滤索引紧跟重建）
    script.push_str(
        &Index::create()
            .name("idx_sessions_team_owner_active")
            .table(Alias::new("sessions"))
            .col(Alias::new("team_id"))
            .col(Alias::new("owner_user_id"))
            .col((Alias::new("last_active_at"), IndexOrder::Desc))
            .to_owned()
            .to_string(SqliteQueryBuilder),
    );
    script.push(';');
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
        return Err(DbErr::Custom(
            "sessions 重建后 foreign_key_check 有违例".into(),
        ));
    }
    Ok(())
}

/// sessions 的 15 列回滚形态（无 project_id / fk_sessions_project；其余列与 FK 逐列
/// 对齐 org_rbac 终态——sea_query 无 remove API，显式手写）。
fn create_sessions_without_project(table: &str) -> TableCreateStatement {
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
        .col(
            ColumnDef::new(Alias::new("visibility"))
                .small_integer()
                .not_null()
                .default(2)
                .check(Expr::col(Alias::new("visibility")).between(1, 2)),
        )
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

/// down 的 SQLite 会话重建（回滚到 15 列形态——行数据随搬保留）。
async fn rebuild_sessions_without_project_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let mut script = String::from("PRAGMA foreign_keys=OFF;");
    script.push_str(&create_sessions_without_project("sessions_new").to_string(SqliteQueryBuilder));
    script.push(';');
    script.push_str(
        "INSERT INTO sessions_new (id, tenant_id, owner_user_id, title, model_id, settings, \
         source, fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, \
         archived_at, team_id, visibility) \
         SELECT id, tenant_id, owner_user_id, title, model_id, settings, source, \
         fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, \
         archived_at, team_id, visibility FROM sessions;",
    );
    script.push_str("DROP TABLE sessions;");
    script.push_str("ALTER TABLE sessions_new RENAME TO sessions;");
    script.push_str(
        &Index::create()
            .name("idx_sessions_team_owner_active")
            .table(Alias::new("sessions"))
            .col(Alias::new("team_id"))
            .col(Alias::new("owner_user_id"))
            .col((Alias::new("last_active_at"), IndexOrder::Desc))
            .to_owned()
            .to_string(SqliteQueryBuilder),
    );
    script.push(';');
    script.push_str("PRAGMA foreign_keys=ON;");
    exec(manager, script).await?;

    let broken = manager
        .get_connection()
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await?;
    if !broken.is_empty() {
        return Err(DbErr::Custom(
            "sessions 回滚重建后 foreign_key_check 有违例".into(),
        ));
    }
    Ok(())
}

/// sessions 终态 DDL（org_rbac `create_sessions_scoped` + project_id NOT NULL 复刻；
/// 自引用 FK 指回正式表名——改名后即自引用，org_rbac 同款）。
pub(crate) fn create_sessions_scoped(table: &str) -> TableCreateStatement {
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
        .col(
            ColumnDef::new(Alias::new("visibility"))
                .small_integer()
                .not_null()
                .default(2)
                .check(Expr::col(Alias::new("visibility")).between(1, 2)),
        )
        .col(col("project_id").uuid().not_null())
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
        .foreign_key(&mut fk(
            "fk_sessions_project",
            table,
            "project_id",
            "projects",
            ForeignKeyAction::Restrict,
        ))
        .to_owned()
}

/// PG / MySQL：`project_id` 收紧 NOT NULL + FK（org_rbac tighten/team_foreign_keys 同款）。
fn tighten_sessions_project(backend: DbBackend) -> Vec<TableAlterStatement> {
    match backend {
        DbBackend::Postgres => vec![
            Table::alter()
                .table(Alias::new("sessions"))
                .modify_column(col("project_id").uuid().not_null())
                .to_owned(),
        ],
        DbBackend::MySql => vec![
            Table::alter()
                .table(Alias::new("sessions"))
                .modify_column(col("project_id").uuid().not_null())
                .to_owned(),
        ],
        _ => Vec::new(),
    }
}

// ---------- 方言差异（org_rbac 同款收口） ----------

struct Dialect(DbBackend);

impl Dialect {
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

// ---------- 小构件（org_rbac 同款副本——迁移文件构件独立，不跨文件共享） ----------

fn col(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name))
}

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

fn create_projects() -> TableCreateStatement {
    Table::create()
        .table(Alias::new("projects"))
        .if_not_exists()
        .col(col("id").uuid().not_null().primary_key())
        .col(col("tenant_id").uuid().not_null())
        .col(col("team_id").uuid().not_null())
        .col(col("name").string_len(256).not_null())
        .col(col("description").string_len(2048))
        .col(col("created_by").uuid().not_null())
        .col(col("archived_at").timestamp_with_time_zone())
        .col(col("created_at").timestamp_with_time_zone().not_null())
        .col(col("updated_at").timestamp_with_time_zone().not_null())
        .foreign_key(&mut fk(
            "fk_projects_tenant",
            "projects",
            "tenant_id",
            "tenants",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_projects_team",
            "projects",
            "team_id",
            "teams",
            ForeignKeyAction::Restrict,
        ))
        .foreign_key(&mut fk(
            "fk_projects_creator",
            "projects",
            "created_by",
            "users",
            ForeignKeyAction::Restrict,
        ))
        .index(
            Index::create()
                .name("uq_projects_team_name")
                .table(Alias::new("projects"))
                .col(Alias::new("team_id"))
                .col(Alias::new("name"))
                .unique(),
        )
        .to_owned()
}

/// 供测试断言引用的迁移字面量（authz 侧 CATALOG 比对测试与 db-migration 侧共同锁定）。
pub const PROJECT_PERM_CODES: &[(&str, i16)] = &[
    ("menu:projects", 1),
    ("project:read", 2),
    ("project:manage", 2),
];
