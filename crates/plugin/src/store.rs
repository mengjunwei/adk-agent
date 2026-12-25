//! plugins 表访问（统一复用 `db_entities::plugins` 实体，避免同表双实体定义漂移）。
pub use db_entities::plugins::{ActiveModel, Column, Entity, Model};

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use util::{AppError, AppResult};
use uuid::Uuid;

pub async fn find_by_team_name(
    db: &db_core::Database,
    team_id: Uuid,
    name: &str,
) -> AppResult<Option<Model>> {
    Entity::find()
        .filter(Column::TeamId.eq(team_id))
        .filter(Column::Name.eq(name))
        .one(db.conn())
        .await
        .map_err(|e| AppError::Database(e.to_string()))
}

pub async fn find_by_id_for_team(
    db: &db_core::Database,
    team_id: Uuid,
    id: Uuid,
) -> AppResult<Option<Model>> {
    Entity::find_by_id(id)
        .filter(Column::TeamId.eq(team_id))
        .one(db.conn())
        .await
        .map_err(|e| AppError::Database(e.to_string()))
}
