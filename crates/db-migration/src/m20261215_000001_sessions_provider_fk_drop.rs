//! 供应商删除始终允许（QA-DEF-P2-09，owner 定案：绑定会话不应逐个手清——关联
//! 几百个会话时「先清会话再删供应商」不成立）：
//! - 撤除 `sessions.provider_id` 的 Restrict 外键——删除供应商不再被约束拦截；
//!   模型侧 CASCADE（fk_llm_models_provider）不变；
//! - 列保留 **NOT NULL**（批4a 必选语义不变），值可为已删除供应商的**历史引用**
//!   （悬空 = 设计内状态，PM 定案口径）；
//! - 运行期必选语义由解析链显式报错兜底：「绑定供应商不存在或已删除——请在会话
//!   设置中重选供应商」（不静默重绑——批4a 显式失败哲学不变）；影响面透明化由
//!   bound-sessions 清单端点承担（删除确认弹窗展开明细）。
//!
//! # SQLite
//! SQLite 无 `ALTER TABLE DROP CONSTRAINT`（且 ADD COLUMN 内联 REFERENCES 无名
//! 可指）——走建表级重建：projects 迁移同款 `create_sessions_scoped` 复用
//! （PRAGMA OFF → sessions_new（provider_id 列无 FK）→ 搬数据 → 换名 → 索引复刻
//! → PRAGMA ON → foreign_key_check）。
//!
//! # 回滚
//! `down` 为有意 no-op：SQLite 无 ADD CONSTRAINT（重建不可逆推），且悬空历史
//! 引用会令重建校验失败——down 仅保持回滚链可步进（偏差登记）。
use sea_orm::{DbBackend, Statement};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            // MySQL：约束有名（provider_binding 迁移 ADD CONSTRAINT 命名）
            DbBackend::MySql => {
                exec(
                    manager,
                    "ALTER TABLE `sessions` DROP FOREIGN KEY `fk_sessions_provider`;".into(),
                )
                .await
            }
            // PG：ADD COLUMN 内联 REFERENCES 的自动命名为 {table}_{col}_fkey
            DbBackend::Postgres => {
                exec(
                    manager,
                    "ALTER TABLE sessions DROP CONSTRAINT sessions_provider_id_fkey;".into(),
                )
                .await
            }
            // SQLite：建表级重建（provider_id 列保留、无 FK）
            DbBackend::Sqlite => rebuild_sessions_sqlite(manager).await,
            _ => Err(DbErr::Custom("unsupported backend".into())),
        }
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // 有意 no-op（见模块注释「回滚」节）：FK 不重建，回滚链仍可步进。
        Ok(())
    }
}

/// SQLite 建表级重建：projects 迁移同款范式（复用 create_sessions_scoped 全量
/// schema，追加 provider_id 列——**无 provider FK**，project/owner/model FK 全保留）。
async fn rebuild_sessions_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let mut script = String::from("PRAGMA foreign_keys=OFF;");
    // 会话全量 schema（org_rbac 终态 + project 必选）+ provider_id（无 FK）
    script.push_str(
        &crate::m20261214_000001_projects::create_sessions_scoped("sessions_new")
            .col(ColumnDef::new(Alias::new("provider_id")).uuid().not_null())
            .to_owned()
            .to_string(SqliteQueryBuilder),
    );
    script.push(';');
    // 搬数据：17 列原样（provider_id 悬空历史引用一并保留）
    script.push_str(
        "INSERT INTO sessions_new (id, tenant_id, owner_user_id, title, model_id, settings, \
         source, fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, \
         archived_at, team_id, visibility, project_id, provider_id) \
         SELECT id, tenant_id, owner_user_id, title, model_id, settings, source, \
         fork_session_id, fork_ordinal, last_active_at, created_at, updated_at, \
         archived_at, team_id, visibility, project_id, provider_id FROM sessions;",
    );
    script.push_str("DROP TABLE sessions;");
    script.push_str("ALTER TABLE sessions_new RENAME TO sessions;");
    // 既有索引复刻（projects 迁移终态：列表索引 + 归档过滤 + project/provider 过滤）
    for idx in [
        (
            "idx_sessions_team_owner_active",
            "CREATE INDEX idx_sessions_team_owner_active ON sessions (team_id, owner_user_id, last_active_at DESC);",
        ),
        (
            "idx_sessions_project",
            "CREATE INDEX idx_sessions_project ON sessions (project_id);",
        ),
        (
            "idx_sessions_provider",
            "CREATE INDEX idx_sessions_provider ON sessions (provider_id);",
        ),
    ] {
        script.push_str(idx.1);
        script.push(';');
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
        return Err(DbErr::Custom(
            "sessions 重建后 foreign_key_check 有违例".into(),
        ));
    }
    Ok(())
}

async fn exec(manager: &SchemaManager<'_>, sql: String) -> Result<(), DbErr> {
    manager
        .get_connection()
        .execute_unprepared(&sql)
        .await
        .map(|_| ())
}
