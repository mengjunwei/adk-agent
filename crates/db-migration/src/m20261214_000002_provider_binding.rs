//! 供应商绑定迁移（批4a-v2，owner 决策：providerId **必填** + 能力自动路由本期实现；
//! 零存量语义——产品未上线，sessions 表无生产行）：
//! - `sessions.provider_id` **NOT NULL** + FK Restrict 一句话语义（空表 `ADD COLUMN
//!   NOT NULL` 三方言合法——无行即无违规；无 DEFAULT、无回填、无删行——数据删除
//!   逻辑不进零存量迁移，QA R-A 安全坚持）；
//! - 必选语义下每会话必有供应商：写侧 404 防探测 + 解析链显式失败（1001）全链
//!   一个行为准则（QA fallback=A 定稿：tag 无匹配/停用/零模型一律显式报错，
//!   不静默降级——防「选了任务类型却跑了别的模型」的行为漂移）。
//!
//! # SQLite
//! 空表 `ADD COLUMN NOT NULL` 无需 DEFAULT（无行可违规）；FK 直接随列定义。
//! 若表有行（仅测试重放场景）ADD 语句显式失败——失败即停好过带着坏数据继续。
//!
//! # 回滚
//! `down` 摘索引、DROP 列（SQLite 需 3.35+，org_rbac 先例）、（无其它结构变更）。
use sea_orm::DbBackend;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        // 一句话语义：空表 ADD COLUMN NOT NULL + FK Restrict（零存量——无回填/无删行）
        let col_type = match backend {
            DbBackend::MySql => "CHAR(36)",
            DbBackend::Sqlite => "uuid_text",
            DbBackend::Postgres => "uuid",
            _ => return Err(DbErr::Custom("unsupported backend".into())),
        };
        exec(
            manager,
            match backend {
                DbBackend::MySql => format!(
                    "ALTER TABLE sessions ADD COLUMN provider_id {col_type} NOT NULL, \
                     ADD CONSTRAINT fk_sessions_provider FOREIGN KEY (provider_id) \
                     REFERENCES llm_providers(id) ON DELETE Restrict;"
                ),
                _ => format!(
                    "ALTER TABLE sessions ADD COLUMN provider_id {col_type} NOT NULL \
                     REFERENCES llm_providers(id) ON DELETE Restrict;"
                ),
            },
        )
        .await?;
        manager
            .exec_stmt(
                Index::create()
                    .name("idx_sessions_provider")
                    .table(Alias::new("sessions"))
                    .col(Alias::new("provider_id"))
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 索引引用列必须先删索引（SQLite DROP COLUMN 对被索引列直接失败）
        manager
            .exec_stmt(
                Index::drop()
                    .name("idx_sessions_provider")
                    .table(Alias::new("sessions"))
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        let backend = manager.get_database_backend();
        if backend == DbBackend::MySql {
            exec(
                manager,
                String::from(
                    "ALTER TABLE sessions DROP FOREIGN KEY fk_sessions_provider, \
                     DROP COLUMN provider_id;",
                ),
            )
            .await?;
        } else {
            exec(
                manager,
                String::from("ALTER TABLE sessions DROP COLUMN provider_id;"),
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
