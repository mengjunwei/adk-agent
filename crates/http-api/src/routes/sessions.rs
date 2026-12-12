//! 会话端点：CRUD + 两段式删除 + 增量游标回放。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use sea_orm::ColumnTrait;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use uuid::Uuid;
use wire::dto::SessionPatch;

use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::state::{AppState, Auth, can_access_session};

#[derive(serde::Deserialize, Default)]
pub struct ListQuery {
    pub mine_only: Option<bool>,
    pub limit: Option<u64>,
    pub before: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    Auth(p): Auth,
    Query(q): Query<ListQuery>,
) -> Response {
    // 持 session:manage_any 可看全租户会话（过渡：团队路由上线后收窄为本团队）
    let manage_any = !q.mine_only.unwrap_or(false)
        && state
            .authz
            .has_perm_in_tenant(p.tenant_id, p.user_id, authz::perms::SESSION_MANAGE_ANY)
            .await
            .unwrap_or(false);
    let owner = if manage_any { None } else { Some(p.user_id) };
    match state
        .sessions
        .list(p.tenant_id, owner, q.limit.unwrap_or(20).min(100), q.before)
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
#[derive(serde::Deserialize)]
pub struct SessionCreateBody {
    pub title: Option<String>,
    pub model_id: Option<String>,
    pub source: Option<i16>,
}

pub async fn create(
    State(state): State<AppState>,
    Auth(p): Auth,
    axum::Json(body): axum::Json<SessionCreateBody>,
) -> Response {
    let model_id = body
        .model_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok());
    // 过渡：会话路由迁到 /api/teams/{team_id}/sessions 之前，新会话落在租户的默认团队
    let team_id = match state.org.default_team_of(p.tenant_id).await {
        Ok(id) => id,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    match state
        .sessions
        .create(
            p.tenant_id,
            team_id,
            p.user_id,
            body.title.as_deref(),
            model_id,
            body.source.unwrap_or(1),
        )
        .await
    {
        Ok(id) => match state.sessions.get(p.tenant_id, id).await {
            Ok(dto) => ok_json(dto),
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
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    match state.sessions.get(p.tenant_id, id).await {
        Ok(dto) => ok_json(dto),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

pub async fn patch(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<SessionPatch>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    match state.sessions.update(p.tenant_id, id, body).await {
        Ok(()) => match state.sessions.get(p.tenant_id, id).await {
            Ok(dto) => ok_json(dto),
            Err(e) => error_response(e, &new_trace_id()),
        },
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 两段式删除：未归档→archive（幂等）；已归档→purge 物理清除。
pub async fn delete(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
    }
    let result = match state.sessions.get(p.tenant_id, id).await {
        Ok(dto) if dto.archived_at.is_none() => state.sessions.archive(p.tenant_id, id).await,
        Ok(_) => state.sessions.purge(p.tenant_id, id).await,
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
        Some(v) => v
            .parse::<i64>()
            .map(Some)
            .map_err(serde::de::Error::custom),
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
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    Query(q): Query<EventsQuery>,
) -> Response {
    if let Err(e) = ensure_access(&state, &p, id).await {
        return error_response(e, &new_trace_id());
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

/// 归属校验：读取会话行拿 owner，交 can_access_session 判定（属主/管理员/session:manage_any/授权读）。
pub(crate) async fn ensure_access(
    state: &AppState,
    p: &authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<()> {
    ensure_access_owner(state, p, session_id).await.map(|_| ())
}

/// 归属校验 + 会话属主读取（Task 13 ledger ④）：run/steer/cancel 的 owner_user_id
/// 统一取 `m.owner_user_id`（会话属主）而非操作者 principal——adk 身份
/// （app/user/session 寻址）在协作者/管理员代操作时保持与会话属主自跑一致，
/// 租约/审批/历史寻址不随操作者漂移。归属判定与 ensure_access 同口径。
pub(crate) async fn ensure_access_owner(
    state: &AppState,
    p: &authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<Uuid> {
    let m = db_entities::sessions::Entity::find_by_id(session_id)
        .filter(db_entities::sessions::Column::TenantId.eq(p.tenant_id))
        .one(state.db.conn())
        .await
        .map_err(db_err)?
        .ok_or(util::AppError::NotFound)?;
    if can_access_session(state, p, m.owner_user_id, session_id)
        .await
        .unwrap_or(false)
    {
        Ok(m.owner_user_id)
    } else {
        Err(util::AppError::Forbidden)
    }
}

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
