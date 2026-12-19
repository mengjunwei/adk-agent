//! 插件管理端点（QA-DEF-P3-PLUGIN 批 1 骨架）：upload/列表/详情/删除/启停五件。
//! 门控临时 SKILL_MANAGE（批 3 管理面引入 plugin 专用码后替换）。
use axum::extract::{Multipart, Path, State};

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::AppState;
use authz::perms;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

fn svc(state: &AppState) -> plugin::PluginService {
    let dir = std::env::var("ADK_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("./data"))
        .join("plugins");
    plugin::PluginService::new(state.inner.db.clone(), dir)
}

fn db_err2(e: sea_orm::DbErr) -> axum::response::Response {
    error_response(util::AppError::Database(e.to_string()), &new_trace_id())
}

fn not_found() -> axum::response::Response {
    error_response(util::AppError::NotFound, &new_trace_id())
}

fn row_json(p: &db_entities::plugins::Model) -> serde_json::Value {
    serde_json::json!({
        "id": p.id.to_string(),
        "teamId": p.team_id.to_string(),
        "name": p.name,
        "version": p.version,
        "displayName": p.display_name,
        "description": p.description,
        "sourceFormat": p.source_format,
        "status": p.status,
        "ownerUserId": p.owner_user_id.to_string(),
        "hasMcp": p.has_mcp,
        "manifestDigest": p.manifest_digest,
        "installedAt": p.installed_at.to_rfc3339(),
        "updatedAt": p.updated_at.to_rfc3339(),
    })
}

/// POST /api/plugins/upload —— multipart 字段 file=tar.gz（≤100MB）。
pub async fn upload(
    State(state): State<AppState>,
    ctx: TeamCtx,
    mut multipart: Multipart,
) -> axum::response::Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let mut bytes: Option<Vec<u8>> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return error_response(
                    util::AppError::Invalid(format!("multipart 解析失败: {e}")),
                    &new_trace_id(),
                );
            }
        };
        if field.name() == Some("file") {
            match field.bytes().await {
                Ok(data) => bytes = Some(data.to_vec()),
                Err(e) => {
                    return error_response(
                        util::AppError::Invalid(format!("文件读取失败: {e}")),
                        &new_trace_id(),
                    );
                }
            }
        }
    }
    let Some(tar_gz) = bytes else {
        return error_response(
            util::AppError::Invalid("multipart 缺 file 字段（tar.gz）".into()),
            &new_trace_id(),
        );
    };
    if tar_gz.len() > 100 * 1024 * 1024 {
        return error_response(
            util::AppError::Invalid("插件包超 100MB 上限".into()),
            &new_trace_id(),
        );
    }
    let svc = svc(&state);
    let outcome = match svc
        .install_tar_gz(ctx.team_id, ctx.principal.user_id, &tar_gz)
        .await
    {
        Ok(o) => o,
        Err(e) => {
            return error_response(util::AppError::Invalid(e), &new_trace_id());
        }
    };
    ok_json(serde_json::json!({
        "id": outcome.id.to_string(),
        "name": outcome.name,
        "displayName": outcome.display_name,
        "sourceFormat": outcome.format.db_value(),
        "skillsCount": outcome.skills_count,
        "hasMcp": outcome.has_mcp,
    }))
}

/// GET /api/plugins —— 本团队插件列表。
pub async fn list(State(state): State<AppState>, ctx: TeamCtx) -> axum::response::Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let rows = match db_entities::plugins::Entity::find()
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .all(state.inner.db.conn())
        .await
    {
        Ok(r) => r,
        Err(e) => return db_err2(e),
    };
    ok_json(rows.iter().map(row_json).collect::<Vec<_>>())
}

/// GET /api/plugins/{id} —— 详情。
pub async fn get_one(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> axum::response::Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let row = match db_entities::plugins::Entity::find_by_id(id)
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .one(state.inner.db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return db_err2(e),
    };
    ok_json(row_json(&row))
}

/// DELETE /api/plugins/{id} —— 删除（目录+元数据行）。
pub async fn delete(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> axum::response::Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let dir = svc(&state).plugins_dir.join(id.to_string());
    if dir.exists()
        && let Err(e) = std::fs::remove_dir_all(&dir)
    {
        return error_response(
            util::AppError::Invalid(format!("删除插件目录失败: {e}")),
            &new_trace_id(),
        );
    }
    let res = db_entities::plugins::Entity::delete_by_id(id)
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .exec(state.inner.db.conn())
        .await;
    match res {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => db_err2(e),
    }
}

/// PATCH /api/plugins/{id}/status —— 启停（插件级先行）。
#[derive(serde::Deserialize)]
pub struct StatusBody {
    pub enabled: bool,
}

pub async fn set_status(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<StatusBody>,
) -> axum::response::Response {
    if let Err(resp) = ctx.require(perms::SKILL_MANAGE) {
        return resp;
    }
    let status = if body.enabled { 1 } else { 0 };
    let res = db_entities::plugins::Entity::find_by_id(id)
        .filter(db_entities::plugins::Column::TeamId.eq(ctx.team_id))
        .one(state.inner.db.conn())
        .await;
    let row = match res {
        Ok(Some(r)) => r,
        _ => return not_found(),
    };
    let am = db_entities::plugins::ActiveModel {
        id: sea_orm::Set(row.id),
        status: sea_orm::Set(status),
        ..Default::default()
    };
    let res = am.update(state.inner.db.conn()).await;
    match res {
        Ok(_) => ok_json(serde_json::json!({ "status": status })),
        Err(e) => error_response(
            util::AppError::Invalid(format!("status 更新调试：{e:?}")),
            &new_trace_id(),
        ),
    }
}
