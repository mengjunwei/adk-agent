//! 测试公共夹具：demo 实体演示 TenantScoped 元数据（db-core 不依赖 db-entities，
//! 用本地实体覆盖网关行为；db-entities 侧的实现契约在 Task 4/5 落实）。
#![allow(dead_code)]
use db_core::{Database, TenantScoped};
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, Schema};
use util::AppResult;

pub mod demo {
    use super::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "demo_rows")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub tenant_id: Uuid,
        pub name: String,
        pub deleted_at: Option<DateTimeUtc>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}

    impl TenantScoped for Entity {
        fn tenant_column() -> Column {
            Column::TenantId
        }
        fn soft_delete_column() -> Option<Column> {
            Some(Column::DeletedAt) // 软删规范 12：时间戳列不进唯一键，过滤走 is_null
        }
    }
}

/// 建库 + 建 demo 表，返回 Database。
pub async fn setup() -> AppResult<Database> {
    let db = Database::test_sqlite().await?;
    let schema = Schema::new(db.backend());
    let stmt = schema.create_table_from_entity(demo::Entity);
    db.conn()
        .execute(&stmt) // sea-orm 2.0：execute 直接接收 TableCreateStatement 等 StatementBuilder
        .await
        .map_err(|e| util::AppError::Database(format!("demo 表创建失败：{e}")))?;
    Ok(db)
}
