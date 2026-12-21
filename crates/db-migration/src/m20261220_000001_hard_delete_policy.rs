//! 硬删裁定迁移（2026-12-20 owner 裁定：全平台所有删除一律硬删，软删机制退役）。
//! 单笔迁移五段（数据态安全——真实库含历史漂移行，E2E 部署实锤后的修订）：
//! ⓪ 历史孤儿行清：父行早已不存在的子行（FK 强制开启前时代漂移——如租户行已被
//!    删而 teams/projects 仍存、属主用户行已被删而 sessions 仍存）按「派生数据不
//!    独立存活」的硬删口径清出。**必须先于 ①**：① 重建后的 foreign_key_check
//!    fail-closed 守卫会在带孤儿数据的真实库上拦停（E2E drill 实锤 33 行违例：
//!    teams×15 / projects×17 / sessions×1）。全部子行删除 + 悬空 fork 指针切割，
//!    方言中性；孤儿集谓词用「IN 孤儿父集 ∪ NOT IN 存活父集」双臂（父行缺失与
//!    父行自身是待清孤儿两态都覆盖）。
//! ① 归属外键退役：teams.created_by / projects.created_by / grants.created_by /
//!    llm_providers.owner_user_id / mcp_servers.owner_user_id / skills.owner_user_id
//!    六处 → users 的 Restrict FK 退役——列保留（溯源语义），对齐
//!    tenants.created_by 无 FK 先例（m14）。用户账号硬删自此不受「创建过资源」
//!    阻塞（资源属团队，不随创建者个体消亡）。
//! ② 存量软删行硬清：users.deleted_at 非空账号（派生链：会话+事件+租约+审批等待+
//!    投递+子代理派生+授权关系，用户行删除后 FK 级联收尾）→ tenants.archived_at
//!    非空租户（归属链全清：成员/团队/项目/会话/角色/资源/board 族，子表先行）。
//!    rebuild 表的 SELECT 逐列 1:1 映射（源列全 NOT NULL 或有 DEFAULT，无
//!    COALESCE 回填面）；UNIQUE 键（uq_teams_tenant_name / uq_projects_team_name /
//!    uq_grants_full / uq_mcp_servers_team_slug / uq_skills_team_slug）源表既有
//!    同键约束——重复行不可能存在，无需预去重。
//! ③ 软删列退役：tenants.archived_at、projects.archived_at、sessions.archived_at、
//!    users.deleted_at、users.deleted_username 五列 DROP。teams.archived_at **保留**
//!    （团队归档/恢复是类停用特性，非删除语义）。users.username 列保留 nullable
//!    形态（SQLite 改 NOT NULL 须整表重建，users 被 8 处 FK 引用不可重建）。
//! ④ 租户名全局唯一索引 uq_tenants_name（N2 收口：应用层判重 4708 的库级兜底——
//!    硬删策略下无重名残留阻碍）。
//!
//! # 回滚
//! down 最小可步进：删唯一索引 + 五列以 nullable 加回。归属 FK 不还原（列值
//! 语义已平移，登记偏差）；硬清的行不可恢复（删除语义下无回收站）。
use sea_orm::{DbBackend, Statement};
use sea_orm_migration::prelude::*;
use sea_query::SqliteQueryBuilder;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();

        // ⓪ 历史孤儿行清（先于 ① 的 rebuild+check：孤儿数据会让 foreign_key_check
        //    fail-closed 拦停部署——E2E drill 实锤）。全段子行删除 + 指针切割，
        //    不删任何父行，FK ON/OFF 均安全；方言中性。
        exec(manager, orphan_sweep_sql()).await?;

        // ① 归属 FK 退役（先于存量硬清：软删用户可能持有 teams/projects 创建者行，
        //    Restrict 不退役则 DELETE FROM users 被阻）
        match backend {
            DbBackend::Sqlite => relax_attribution_fks_sqlite(manager).await?,
            DbBackend::Postgres => {
                for sql in [
                    "ALTER TABLE teams DROP CONSTRAINT fk_teams_creator",
                    "ALTER TABLE projects DROP CONSTRAINT fk_projects_creator",
                    "ALTER TABLE llm_providers DROP CONSTRAINT fk_llm_providers_owner",
                    "ALTER TABLE mcp_servers DROP CONSTRAINT fk_mcp_servers_owner",
                    "ALTER TABLE skills DROP CONSTRAINT fk_skills_owner",
                    "ALTER TABLE grants DROP CONSTRAINT fk_grants_creator",
                ] {
                    exec(manager, sql.to_string()).await?;
                }
            }
            _ => {
                for sql in [
                    "ALTER TABLE `teams` DROP FOREIGN KEY `fk_teams_creator`",
                    "ALTER TABLE `projects` DROP FOREIGN KEY `fk_projects_creator`",
                    "ALTER TABLE `llm_providers` DROP FOREIGN KEY `fk_llm_providers_owner`",
                    "ALTER TABLE `mcp_servers` DROP FOREIGN KEY `fk_mcp_servers_owner`",
                    "ALTER TABLE `skills` DROP FOREIGN KEY `fk_skills_owner`",
                    "ALTER TABLE `grants` DROP FOREIGN KEY `fk_grants_creator`",
                ] {
                    exec(manager, sql.to_string()).await?;
                }
            }
        }

        // ② 存量软删行硬清（派生链全清；顺序 = FK 拓扑子表先行）
        exec(manager, purge_soft_deleted_sql()).await?;

        // ③ 软删列退役（列上无索引无 FK，三方言 DROP COLUMN 直落）
        for sql in [
            "ALTER TABLE tenants DROP COLUMN archived_at",
            "ALTER TABLE projects DROP COLUMN archived_at",
            "ALTER TABLE sessions DROP COLUMN archived_at",
            "ALTER TABLE users DROP COLUMN deleted_at",
            "ALTER TABLE users DROP COLUMN deleted_username",
        ] {
            exec(manager, sql.to_string()).await?;
        }

        // ④ 租户名全局唯一（QA 补漏 D-2/N2 收口：应用层判重（create/patch 4708）
        //    保留前置报错形态，本索引为库级兜底——硬删后无同名残留行）
        manager
            .exec_stmt(
                Index::create()
                    .name("uq_tenants_name")
                    .table(Alias::new("tenants"))
                    .col(Alias::new("name"))
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Index::drop()
                    .name("uq_tenants_name")
                    .table(Alias::new("tenants"))
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        // 软删列回植（返工对照——发现 #4 同族 PG 缺陷，矩阵 roundtrip 复核发现）：
        // 原 raw SQL 直写 `timestamp_with_time_zone`——那是 sea_query 的枚举字面量
        // 而非 PG/MySQL 类型名（PG 实名 timestamptz / timestamp with time zone），
        // PG down 首步即败。改 sea_query alter 渲染，与 init 建列同型（三方言各归
        // 其名：PG timestamptz / MySQL timestamp / SQLite text）。
        manager
            .alter_table(
                Table::alter()
                    .table(Alias::new("users"))
                    .add_column(col("deleted_username").string_len(64))
                    .to_owned(),
            )
            .await?;
        for (table, col_name) in [
            ("users", "deleted_at"),
            ("sessions", "archived_at"),
            ("projects", "archived_at"),
            ("tenants", "archived_at"),
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .add_column(col(col_name).timestamp_with_time_zone())
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

async fn exec(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
}

// ---------- ① SQLite 归属 FK 退役（表级重建，org_rbac 先例手法） ----------

fn col(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name))
}

/// 到 `teams` / `tenants` 主键的外键（被引用列恒为 `id`）。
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

fn visibility_col(default: i16) -> ColumnDef {
    ColumnDef::new(Alias::new("visibility"))
        .small_integer()
        .not_null()
        .default(default)
        .check(Expr::col(Alias::new("visibility")).between(1, 2))
        .to_owned()
}

fn unique_on(table: &str, name: &str, cols: &[&str]) -> IndexCreateStatement {
    let mut idx = Index::create();
    idx.unique();
    idx.name(name);
    idx.table(Alias::new(table));
    for c in cols {
        idx.col(Alias::new(*c));
    }
    idx.to_owned()
}

fn plain_index(table: &str, name: &str, cols: &[&str]) -> IndexCreateStatement {
    let mut idx = Index::create();
    idx.name(name);
    idx.table(Alias::new(table));
    for c in cols {
        idx.col(Alias::new(*c));
    }
    idx.to_owned()
}

/// 六表重建：目标形态逐列复刻（含 archived_at 原值搬运——②段判别仍需该列），
/// 仅去 user 归属 FK；PRAGMA OFF → 逐表 建/搬/删/换名 → PRAGMA ON → 完整性校验。
async fn relax_attribution_fks_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let mut script = String::from("PRAGMA foreign_keys=OFF;");
    let rebuilds: Vec<(&str, TableCreateStatement, &str, Vec<IndexCreateStatement>)> = vec![
        (
            "teams",
            Table::create()
                .table(Alias::new("teams_new"))
                .col(col("id").uuid().not_null().primary_key())
                .col(col("tenant_id").uuid().not_null())
                .col(col("name").string_len(128).not_null())
                .col(col("created_by").uuid().not_null())
                .col(col("created_at").timestamp_with_time_zone().not_null())
                .col(col("archived_at").timestamp_with_time_zone())
                .foreign_key(&mut fk(
                    "fk_teams_tenant",
                    "teams_new",
                    "tenant_id",
                    "tenants",
                    ForeignKeyAction::Restrict,
                ))
                .to_owned(),
            "\"id\", \"tenant_id\", \"name\", \"created_by\", \"created_at\", \"archived_at\"",
            vec![unique_on(
                "teams",
                "uq_teams_tenant_name",
                &["tenant_id", "name"],
            )],
        ),
        (
            "projects",
            Table::create()
                .table(Alias::new("projects_new"))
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
                    "projects_new",
                    "tenant_id",
                    "tenants",
                    ForeignKeyAction::Restrict,
                ))
                .foreign_key(&mut fk(
                    "fk_projects_team",
                    "projects_new",
                    "team_id",
                    "teams",
                    ForeignKeyAction::Restrict,
                ))
                .to_owned(),
            "\"id\", \"tenant_id\", \"team_id\", \"name\", \"description\", \"created_by\", \
             \"archived_at\", \"created_at\", \"updated_at\"",
            vec![unique_on(
                "projects",
                "uq_projects_team_name",
                &["team_id", "name"],
            )],
        ),
        (
            "llm_providers",
            Table::create()
                .table(Alias::new("llm_providers_new"))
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
                    "llm_providers_new",
                    "team_id",
                    "teams",
                    ForeignKeyAction::Restrict,
                ))
                .to_owned(),
            "\"id\", \"tenant_id\", \"name\", \"protocol\", \"base_url\", \"api_key_enc\", \
             \"key_suffix\", \"enabled\", \"team_id\", \"visibility\", \"owner_user_id\"",
            vec![plain_index(
                "llm_providers",
                "idx_llm_providers_team",
                &["team_id"],
            )],
        ),
        (
            "mcp_servers",
            Table::create()
                .table(Alias::new("mcp_servers_new"))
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
                // display_name（m20261219_000001 追加，终态形态逐列复刻不可漏）
                .col(
                    ColumnDef::new(Alias::new("display_name"))
                        .string_len(256)
                        .not_null()
                        .default(""),
                )
                .foreign_key(&mut fk(
                    "fk_mcp_servers_team",
                    "mcp_servers_new",
                    "team_id",
                    "teams",
                    ForeignKeyAction::Restrict,
                ))
                .to_owned(),
            "\"id\", \"tenant_id\", \"slug\", \"transport\", \"command\", \"args\", \"env_enc\", \
             \"env_mask\", \"base_url\", \"headers_enc\", \"headers_mask\", \"enabled\", \
             \"team_id\", \"visibility\", \"owner_user_id\", \"display_name\"",
            vec![
                unique_on(
                    "mcp_servers",
                    "uq_mcp_servers_team_slug",
                    &["team_id", "slug"],
                ),
                plain_index("mcp_servers", "idx_mcp_servers_team", &["team_id"]),
            ],
        ),
        (
            "skills",
            Table::create()
                .table(Alias::new("skills_new"))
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
                // display_name（m20261219_000001 追加，终态形态逐列复刻不可漏）
                .col(
                    ColumnDef::new(Alias::new("display_name"))
                        .string_len(256)
                        .not_null()
                        .default(""),
                )
                .foreign_key(&mut fk(
                    "fk_skills_team",
                    "skills_new",
                    "team_id",
                    "teams",
                    ForeignKeyAction::Restrict,
                ))
                .to_owned(),
            "\"id\", \"tenant_id\", \"slug\", \"version\", \"description\", \"tags\", \
             \"allowed_tools\", \"refs\", \"trigger_only\", \"content\", \"builtin\", \
             \"enabled\", \"created_at\", \"updated_at\", \"team_id\", \"visibility\", \
             \"owner_user_id\", \"display_name\"",
            vec![
                unique_on("skills", "uq_skills_team_slug", &["team_id", "slug"]),
                plain_index("skills", "idx_skills_team", &["team_id"]),
            ],
        ),
        (
            "grants",
            Table::create()
                .table(Alias::new("grants_new"))
                .col(col("id").uuid().not_null().primary_key())
                .col(col("tenant_id").uuid().not_null())
                .col(
                    ColumnDef::new(Alias::new("subject_type"))
                        .small_integer()
                        .not_null()
                        .check(Expr::col(Alias::new("subject_type")).between(1, 3)),
                )
                .col(col("subject_id").uuid().not_null())
                .col(col("resource_type").string_len(32).not_null())
                .col(col("resource_id").uuid().not_null())
                .col(col("relation").string_len(32).not_null())
                .col(col("created_by").uuid().not_null())
                .col(col("created_at").timestamp_with_time_zone().not_null())
                .to_owned(),
            "\"id\", \"tenant_id\", \"subject_type\", \"subject_id\", \"resource_type\", \
             \"resource_id\", \"relation\", \"created_by\", \"created_at\"",
            vec![
                unique_on(
                    "grants",
                    "uq_grants_full",
                    &[
                        "tenant_id",
                        "subject_type",
                        "subject_id",
                        "resource_type",
                        "resource_id",
                        "relation",
                    ],
                ),
                plain_index(
                    "grants",
                    "idx_grants_tenant_subject",
                    &["tenant_id", "subject_type", "subject_id"],
                ),
            ],
        ),
    ];
    for (table, create, copy_cols, indexes) in rebuilds {
        script.push_str(&create.to_string(SqliteQueryBuilder));
        script.push(';');
        script.push_str(&format!(
            "INSERT INTO {t}_new ({cols}) SELECT {cols} FROM {t};",
            t = table,
            cols = copy_cols
        ));
        script.push(';');
        script.push_str(&format!("DROP TABLE {table};"));
        script.push_str(&format!("ALTER TABLE {table}_new RENAME TO {table};"));
        for idx in indexes {
            script.push_str(&idx.to_string(SqliteQueryBuilder));
            script.push(';');
        }
    }
    // 外键开关回位（org_rbac 同款收口：PRAGMA 是连接级状态，池化连接不回位会让
    // 该连接上后续所有写入失去 FK 约束）
    script.push_str("PRAGMA foreign_keys=ON;");
    exec(manager, script).await?;

    // 外键完整性：重建后的任何悬空引用在此显式失败（org_rbac 同款收口）
    let broken = manager
        .get_connection()
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await?;
    if !broken.is_empty() {
        return Err(DbErr::Custom(format!(
            "hard_delete_policy 迁移：归属 FK 退役重建后外键校验失败（{} 行违例）",
            broken.len()
        )));
    }
    Ok(())
}

// ---------- ⓪ 历史孤儿行清（父行不存在的漂移子行；FK 强制开启前时代遗留） ----------

/// 孤儿清刷（子行删除 + 指针切割；方言中性，`NOT IN` 子查询列全为 NOT NULL 主键
/// ——无 NULL 三值逻辑陷阱；孤儿集谓词双臂 = 父行缺失 ∪ 父行自身是待清孤儿）。
/// 只删子行不删任何父行，先于 ① 的 rebuild+check 与 ② 的软删硬清。
fn orphan_sweep_sql() -> String {
    const ORPHAN_TEAMS: &str =
        "SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants)";
    const ORPHAN_ROLES: &str =
        "SELECT id FROM roles WHERE tenant_id NOT IN (SELECT id FROM tenants)";
    const ORPHAN_PROJECTS: &str = "SELECT id FROM projects WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN (SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants))";
    const ORPHAN_SESSIONS: &str = "SELECT id FROM sessions WHERE team_id NOT IN (SELECT id FROM teams) \
     OR team_id IN (SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants)) \
     OR project_id NOT IN (SELECT id FROM projects) \
     OR project_id IN (SELECT id FROM projects WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN (SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants))) \
     OR owner_user_id NOT IN (SELECT id FROM users)";
    let mut sql = String::new();
    let mut stmt = |s: &str| {
        sql.push_str(s);
        sql.push(';');
    };

    // 派生面清刷谓词：会话已消失 ∪ 会话本体是待清孤儿（两态都清——无 FK 表不级联）
    let derived_missing =
        format!("session_id NOT IN (SELECT id FROM sessions) OR session_id IN ({ORPHAN_SESSIONS})");

    // 会话派生面（无 FK/豁免②——不级联，显式先清）
    stmt(&format!(
        "DELETE FROM session_events WHERE {derived_missing}"
    ));
    stmt(&format!(
        "DELETE FROM session_assignments WHERE {derived_missing}"
    ));
    stmt(&format!(
        "DELETE FROM approval_pending WHERE {derived_missing}"
    ));
    stmt(&format!(
        "DELETE FROM pending_injections WHERE {derived_missing}"
    ));
    stmt(&format!(
        "DELETE FROM subagent_launches WHERE parent_session_id NOT IN (SELECT id FROM sessions) \
     OR parent_session_id IN ({ORPHAN_SESSIONS}) OR tenant_id NOT IN (SELECT id FROM tenants)"
    ));
    stmt(&format!("DELETE FROM goals WHERE {derived_missing}"));
    // 会话孤儿的 fork 子指针切割（悬空源 + 即将删除的孤儿源两臂——fk_sessions_fork_src
    // Restrict 前置解除；切割谓词与下方会话本体删除谓词同构）
    stmt(
        "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id IS NOT NULL \
     AND (fork_session_id NOT IN (SELECT id FROM sessions) \
     OR fork_session_id IN (SELECT id FROM sessions WHERE team_id NOT IN (SELECT id FROM teams) \
     OR team_id IN (SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants)) \
     OR project_id NOT IN (SELECT id FROM projects) \
     OR project_id IN (SELECT id FROM projects WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN (SELECT id FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants))) \
     OR owner_user_id NOT IN (SELECT id FROM users)))",
    );
    // 附件：悬空会话挂点置 NULL（行保留，owner 面 GC 兜底）；属主已消失的行删除
    stmt(
        "UPDATE attachments SET session_id = NULL WHERE session_id IS NOT NULL \
     AND session_id NOT IN (SELECT id FROM sessions)",
    );
    stmt("DELETE FROM attachments WHERE owner_user_id NOT IN (SELECT id FROM users)");
    // 用户旁表（FK Cascade 面——历史 FK-OFF 漂移的悬空行显式清）
    stmt("DELETE FROM api_tokens WHERE user_id NOT IN (SELECT id FROM users)");
    stmt("DELETE FROM user_identities WHERE user_id NOT IN (SELECT id FROM users)");
    stmt(
        "DELETE FROM approval_rules WHERE user_id NOT IN (SELECT id FROM users) \
     OR tenant_id NOT IN (SELECT id FROM tenants)",
    );
    stmt("DELETE FROM shell_rules WHERE tenant_id NOT IN (SELECT id FROM tenants)");
    // 授权/模型/成员/角色权限/插件（孤儿租户与孤儿团队两臂）
    stmt("DELETE FROM grants WHERE tenant_id NOT IN (SELECT id FROM tenants)");
    stmt(
        "DELETE FROM llm_models WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR provider_id NOT IN (SELECT id FROM llm_providers)",
    );
    stmt(&format!(
        "DELETE FROM role_permissions WHERE role_id NOT IN (SELECT id FROM roles) \
     OR role_id IN ({ORPHAN_ROLES})"
    ));
    stmt(&format!(
        "DELETE FROM team_members WHERE team_id NOT IN (SELECT id FROM teams) \
     OR team_id IN ({ORPHAN_TEAMS}) OR user_id NOT IN (SELECT id FROM users) \
     OR role_id NOT IN (SELECT id FROM roles) OR role_id IN ({ORPHAN_ROLES})"
    ));
    stmt(&format!(
        "DELETE FROM plugins WHERE team_id NOT IN (SELECT id FROM teams) \
     OR team_id IN ({ORPHAN_TEAMS})"
    ));
    // 会话本体（孤儿租户/孤儿团队/孤儿项目/属主消失四臂；goals 随 FK CASCADE，
    // attachments.session_id SetNull——均已前置显式处理）
    stmt(&format!(
        "DELETE FROM sessions WHERE id IN ({ORPHAN_SESSIONS})"
    ));
    // 孤儿项目/资源/团队（会话已清，Restrict 不再受阻）
    stmt(&format!(
        "DELETE FROM projects WHERE id IN ({ORPHAN_PROJECTS})"
    ));
    stmt(&format!(
        "DELETE FROM llm_providers WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN ({ORPHAN_TEAMS})"
    ));
    stmt(&format!(
        "DELETE FROM mcp_servers WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN ({ORPHAN_TEAMS})"
    ));
    stmt(&format!(
        "DELETE FROM skills WHERE tenant_id NOT IN (SELECT id FROM tenants) \
     OR team_id NOT IN (SELECT id FROM teams) OR team_id IN ({ORPHAN_TEAMS})"
    ));
    // board 族（孤儿租户）
    stmt("DELETE FROM board_posts WHERE board_id NOT IN (SELECT board_id FROM boards)");
    stmt("DELETE FROM board_channels WHERE board_id NOT IN (SELECT board_id FROM boards)");
    stmt("DELETE FROM boards WHERE tenant_id NOT IN (SELECT id FROM tenants)");
    // 孤儿角色与孤儿团队本体
    stmt("DELETE FROM roles WHERE tenant_id NOT IN (SELECT id FROM tenants)");
    stmt("DELETE FROM teams WHERE tenant_id NOT IN (SELECT id FROM tenants)");
    sql
}

// ---------- ② 存量软删行硬清（子表先行；三方言公共子集 SQL） ----------

fn purge_soft_deleted_sql() -> String {
    const DEAD_USERS: &str = "SELECT id FROM users WHERE deleted_at IS NOT NULL";
    const DEAD_USERS_SESSIONS: &str = "SELECT id FROM sessions WHERE owner_user_id IN (SELECT id FROM users WHERE deleted_at IS NOT NULL)";
    const DEAD_TENANTS: &str = "SELECT id FROM tenants WHERE archived_at IS NOT NULL";
    const DEAD_TENANTS_SESSIONS: &str = "SELECT id FROM sessions WHERE tenant_id IN (SELECT id FROM tenants WHERE archived_at IS NOT NULL)";
    let mut sql = String::new();
    let mut stmt = |s: &str| {
        sql.push_str(s);
        sql.push(';');
    };

    // —— 软删账号（users.deleted_at 非空）——
    // 会话旁表（无 FK，不级联：显式先清）
    stmt(&format!(
        "DELETE FROM session_events WHERE session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM session_assignments WHERE session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM approval_pending WHERE owner_user_id IN ({DEAD_USERS}) OR session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM pending_injections WHERE session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM subagent_launches WHERE parent_session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    // fork 自引用 Restrict：指向待删账号会话的指针全部切割（含同账号 fork 链）
    stmt(&format!(
        "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id IN ({DEAD_USERS_SESSIONS})"
    ));
    // 授权关系：本账号创建（Restrict 已退役仍显式清）与指向本账号（subject 无 FK）
    stmt(&format!(
        "DELETE FROM grants WHERE created_by IN ({DEAD_USERS}) OR subject_id IN ({DEAD_USERS})"
    ));
    // 用户行：FK 级联收尾（sessions→goals、api_tokens、user_identities、
    // approval_rules、attachments、team_members）
    stmt("DELETE FROM users WHERE deleted_at IS NOT NULL");

    // —— 软删租户（tenants.archived_at 非空）——
    // board 族（boards→channels/posts Cascade；显式子表先行保三方言一致）
    stmt(&format!(
        "DELETE FROM board_posts WHERE board_id IN (SELECT board_id FROM boards WHERE tenant_id IN ({DEAD_TENANTS}))"
    ));
    stmt(&format!(
        "DELETE FROM board_channels WHERE board_id IN (SELECT board_id FROM boards WHERE tenant_id IN ({DEAD_TENANTS}))"
    ));
    stmt(&format!(
        "DELETE FROM boards WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 会话旁表
    stmt(&format!(
        "DELETE FROM session_events WHERE session_id IN ({DEAD_TENANTS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM session_assignments WHERE session_id IN ({DEAD_TENANTS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM approval_pending WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM pending_injections WHERE session_id IN ({DEAD_TENANTS_SESSIONS})"
    ));
    stmt(&format!(
        "DELETE FROM subagent_launches WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 会话本体：fork 子行先行再清父行（goals 随 sessions FK Cascade）
    stmt(&format!(
        "DELETE FROM sessions WHERE tenant_id IN ({DEAD_TENANTS}) AND fork_session_id IS NOT NULL"
    ));
    stmt(&format!(
        "DELETE FROM sessions WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 审批规则/壳规则/附件/授权
    stmt(&format!(
        "DELETE FROM approval_rules WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM shell_rules WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM attachments WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM grants WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 资源表（插件按 team 归属；模型→供应商级联前置显式清）
    stmt(&format!(
        "DELETE FROM plugins WHERE team_id IN (SELECT id FROM teams WHERE tenant_id IN ({DEAD_TENANTS}))"
    ));
    stmt(&format!(
        "DELETE FROM llm_models WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM llm_providers WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM mcp_servers WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM skills WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 组织结构（成员行先于角色——role_id Restrict）
    stmt(&format!(
        "DELETE FROM team_members WHERE team_id IN (SELECT id FROM teams WHERE tenant_id IN ({DEAD_TENANTS}))"
    ));
    stmt(&format!(
        "DELETE FROM projects WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM teams WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    stmt(&format!(
        "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id IN ({DEAD_TENANTS}))"
    ));
    stmt(&format!(
        "DELETE FROM roles WHERE tenant_id IN ({DEAD_TENANTS})"
    ));
    // 租户行本体
    stmt("DELETE FROM tenants WHERE archived_at IS NOT NULL");
    sql
}
