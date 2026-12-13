//! 会话端点：CRUD + 两段式删除 + 增量游标回放。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use sea_orm::ColumnTrait;
use uuid::Uuid;
use wire::dto::SessionPatch;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::context::load_session_ctx;
use crate::state::AppState;

#[derive(serde::Deserialize, Default)]
pub struct ListQuery {
    pub mine_only: Option<bool>,
    pub limit: Option<u64>,
    pub before: Option<String>,
}

/// 团队域列表（组织基座 Task 4.4：路由 /api/teams/{team_id}/sessions）——
/// 持 `session:manage_any` 可看全团队，否则仅本人会话。
pub async fn list(
    State(state): State<AppState>,
    ctx: crate::context::TeamCtx,
    Query(q): Query<ListQuery>,
) -> Response {
    // C3 终裁（PM，spec §4.2 为唯一依据）：列表 = 纯成员语义——TeamCtx 提取成功
    // 即可列（自己的 ∪ 被授权的 ∪ manage_any 全团队）；session:create 只守新建
    // 与上传；成员侧列表无 403 分支，非成员/不存在/已归档一律 404 防探测。
    // mine_only=true 恒严格本人。
    let mine_only = q.mine_only.unwrap_or(false);
    let manage_any = !mine_only && ctx.perms.contains(authz::perms::SESSION_MANAGE_ANY);
    let (owner, grant_ids) = if manage_any {
        (None, Vec::new())
    } else {
        let grant_ids = if mine_only {
            Vec::new()
        } else {
            match db_entities::grants::Entity::find()
                .filter(db_entities::grants::Column::TenantId.eq(ctx.tenant_id))
                .filter(db_entities::grants::Column::SubjectId.eq(ctx.principal.user_id))
                .filter(db_entities::grants::Column::ResourceType.eq("session"))
                .all(state.db.conn())
                .await
            {
                Ok(rows) => rows.into_iter().map(|g| g.resource_id).collect(),
                Err(e) => return error_response(crate::routes::db_err(e), &new_trace_id()),
            }
        };
        (Some(ctx.principal.user_id), grant_ids)
    };
    match state
        .sessions
        .list_for_team(ctx.team_id, owner, grant_ids, q.limit.unwrap_or(20).min(100), q.before)
        .await
    {
        Ok(items) => {
            // phase3 定稿 Page<T>.next_cursor: Option<String>——列表游标取末条 last_active_at
            // （to_dto 已产 RFC3339，客户端原样回传 ?before= 实现增量翻页）
            let next_cursor = items.last().map(|d| d.last_active_at.clone());
            ok_json(wire::dto::Page { items, next_cursor })
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// phase3 dto 定稿无 CreateSessionRequest：http-api 层最简内联结构。
/// 契约口径（T1.4 定稿）：camelCase 为主形（modelId），`model_id` 经 alias
/// 兼容过渡期 snake 形——两种形状都收，杜绝 serde 静默丢字段。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCreateBody {
    pub title: Option<String>,
    #[serde(alias = "model_id")]
    pub model_id: Option<String>,
    pub source: Option<i16>,
}

/// 新建会话（组织基座 Task 4.4：路由 /api/teams/{team_id}/sessions）——归属
/// 即路径团队；门控 `session:create`。
pub async fn create(
    State(state): State<AppState>,
    ctx: crate::context::TeamCtx,
    axum::Json(body): axum::Json<SessionCreateBody>,
) -> Response {
    if let Err(resp) = ctx.require(authz::perms::SESSION_CREATE) {
        return resp;
    }
    let model_id = body
        .model_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok());
    match state
        .sessions
        .create(
            ctx.tenant_id,
            ctx.team_id,
            ctx.principal.user_id,
            body.title.as_deref(),
            model_id,
            body.source.unwrap_or(1),
        )
        .await
    {
        Ok(id) => match state.sessions.get(ctx.tenant_id, id).await {
            Ok(mut dto) => {
                dto.my_relation = "owner".into();
                ok_json(dto)
            }
            Err(e) => error_response(e, &new_trace_id()),
        },
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// GET 单查（流程测试发现：路由只注册了 patch/delete——前端聊天页挂载第一
/// 请求 `GET /api/sessions/{id}`（hooks.ts useSessionMeta）恒 405，整页数据
/// 加载失败即用户所见"回显不出来"主因之一。鉴权/回读形态对齐 patch 既有口径）。
pub async fn get_one(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    Path(id): Path<Uuid>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if let Err(resp) = sctx.require_read() {
        return resp;
    }
    match state.sessions.get(sctx.tenant_id, id).await {
        Ok(mut dto) => {
            dto.my_relation = relation_tag(sctx.relation).into();
            ok_json(dto)
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// SessionRelation → wire my_relation 串（"" = 无关系）。
fn relation_tag(r: crate::context::SessionRelation) -> &'static str {
    match r {
        crate::context::SessionRelation::Owner => "owner",
        crate::context::SessionRelation::Admin => "admin",
        crate::context::SessionRelation::Editor => "editor",
        crate::context::SessionRelation::Viewer => "viewer",
        crate::context::SessionRelation::None => "",
    }
}

pub async fn patch(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<SessionPatch>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if let Err(resp) = sctx.require_write() {
        return resp;
    }
    match state.sessions.update(sctx.tenant_id, id, body).await {
        Ok(()) => match state.sessions.get(sctx.tenant_id, id).await {
            Ok(mut dto) => {
                dto.my_relation = relation_tag(sctx.relation).into();
                ok_json(dto)
            }
            Err(e) => error_response(e, &new_trace_id()),
        },
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 两段式删除：未归档→archive（幂等）；已归档→purge 物理清除。
pub async fn delete(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    Path(id): Path<Uuid>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // §4.2 删除 = 属主 ∨ `session:manage_any`（editor 授权不含删除——与写域分离）
    if let Err(resp) = sctx.require_delete() {
        return resp;
    }
    let result = match state.sessions.get(sctx.tenant_id, id).await {
        Ok(dto) if dto.archived_at.is_none() => state.sessions.archive(sctx.tenant_id, id).await,
        Ok(_) => state.sessions.purge(sctx.tenant_id, id).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 事件游标查询串。cursor 契约为"空串=从头回放"（phase4 定稿，前端 hooks.ts
/// 恒拼 `?cursor=`）——axum 默认对空串整数直接 400，真机流程测试实证每次打开
/// 会话回放必失败（回显不出来主因）。自定义反序列化：空串归 None。
fn empty_str_as_none_i64<'de, D>(de: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = <Option<String> as serde::Deserialize>::deserialize(de)?;
    match s.as_deref() {
        None | Some("") => Ok(None),
        Some(v) => v.parse::<i64>().map(Some).map_err(serde::de::Error::custom),
    }
}

#[derive(serde::Deserialize, Default)]
pub struct EventsQuery {
    #[serde(default, deserialize_with = "empty_str_as_none_i64")]
    pub cursor: Option<i64>,
    pub limit: Option<u64>,
}

/// 增量游标回放：ordinal > cursor 严格递增（§2.1 规范 9，禁全量拉取）。
pub async fn events(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    Path(id): Path<Uuid>,
    Query(q): Query<EventsQuery>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if let Err(resp) = sctx.require_read() {
        return resp;
    }
    let limit = q.limit.unwrap_or(200).min(1000);
    match state
        .transcript
        .read(id, q.cursor.unwrap_or(0), limit)
        .await
    {
        Ok(rows) => {
            let items = rows
                .iter()
                .map(|e| wire::dto::EventDto {
                    ordinal: e.ordinal,
                    // EventKind i16 常量 → snake_case 事件名（与 SSE 落库 kind 同名）
                    kind: kind_name(e.kind),
                    // EventRole i16 → dto i32
                    role: e.role.map(i32::from),
                    text: e.text.clone(),
                    meta: e.meta.clone(),
                    input_tokens: e.input_tokens.map(i64::from),
                    output_tokens: e.output_tokens.map(i64::from),
                    created_at: e.created_at.to_rfc3339(),
                })
                .collect::<Vec<_>>();
            // phase3 定稿 next_cursor: Option<String>——游标为末条 ordinal
            // （无新事件时回显请求游标）
            let next_cursor = items
                .last()
                .map(|i| i.ordinal.to_string())
                .or_else(|| q.cursor.map(|c| c.to_string()));
            ok_json(wire::dto::Page { items, next_cursor })
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// session_events.kind（EventKind i16 常量组，phase2 权威）→ snake_case 事件名
/// （16 种全覆盖，与 SSE 落库 kind 同名；wire::dto::EventDto.kind 为 String）。
fn kind_name(kind: i16) -> String {
    use transcript::EventKind as K;
    match kind {
        K::MESSAGE => "message",
        K::TOOL_CALL => "tool_call",
        K::TOOL_RESULT => "tool_result",
        K::THINKING => "thinking",
        K::USAGE => "usage",
        K::CHECKPOINT => "checkpoint",
        K::MODEL_SWITCHED => "model_switched",
        K::COMPACTED => "compacted",
        K::ARTIFACT => "artifact",
        K::STEER => "steer",
        K::RUN_STARTED => "run_started",
        K::RUN_FINISHED => "run_finished",
        K::RUN_ERROR => "run_error",
        K::RUN_INTERRUPTED => "run_interrupted",
        K::APPROVAL_REQUESTED => "approval_requested",
        // 终态行（回填成功/超时自动拒绝）：缺此映射时回放把 kind 翻成 "unknown"，
        // 交互卡终态永远不可见（真机：点允许→刷新→又是审批按钮的回放侧成因之一）
        K::APPROVAL_RESOLVED => "approval_resolved",
        _ => "unknown",
    }
    .to_string()
}

/// 归属校验（组织基座 Task 4.4）：经 [`load_session_ctx`] 读关系，可读即过
///（属主/admin/editor/viewer/manage_any）。
pub(crate) async fn ensure_access(
    state: &AppState,
    p: &authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<()> {
    let ctx = load_session_ctx(state, p, session_id).await?;
    if ctx.can_read() {
        Ok(())
    } else {
        Err(util::AppError::Forbidden)
    }
}

/// 归属校验 + 会话属主读取（Task 13 ledger ④）：run/steer/cancel 的 owner_user_id
/// 统一取会话行属主而非操作者 principal——adk 身份（app/user/session 寻址）在
/// 协作者/管理员代操作时保持与会话属主自跑一致。可读判定 + 可写区分经
/// `require_write`，此处保持"可读即放行 + 返回属主"（run 族签名兼容）。
pub(crate) async fn ensure_access_owner(
    state: &AppState,
    p: &authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<Uuid> {
    let ctx = load_session_ctx(state, p, session_id).await?;
    if ctx.can_read() {
        Ok(ctx.row.owner_user_id)
    } else {
        Err(util::AppError::Forbidden)
    }
}

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
