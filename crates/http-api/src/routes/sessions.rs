//! 会话端点：CRUD + 两段式删除 + 增量游标回放。
use axum::extract::{Path, Query, State};
use axum::response::Response;
use sea_orm::ColumnTrait;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use sea_orm::{QueryOrder, QuerySelect};
use uuid::Uuid;
use wire::dto::SessionPatch;

use crate::context::load_session_ctx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

#[derive(serde::Deserialize, Default)]
pub struct ListQuery {
    pub mine_only: Option<bool>,
    pub limit: Option<u64>,
    pub before: Option<String>,
    /// 项目过滤（P2 项目域批 2）：`<uuid>` = 指定项目 / `none` = 未挂项目 /
    /// 缺省 = 全部。列表过滤是查询语义（QA R-c 定稿）：不存在的 project_id → 空列表，
    /// 不适用资源 404 防探测。
    pub project_id: Option<String>,
}

/// GET /api/sessions（QA-DEF-P3-GLOBALVIEW 一期）：跨团队聚合列表——用户所在
/// 团队集 × 行级可见性（manage_any 团队全量 ∨ 团队可见 ∨ own ∨ session grant）
/// × 子代理子会话排除；游标 last_active_at 全局序（单表查询无合并面）。
/// 行内 teamId 已在 SessionDto（前端 join 团队名；单团队时前端隐藏归属标注——
/// 数据驱动显隐，owner 裁定）。写路径 /api/sessions/{id} 本就跨团队（load_session_ctx
/// 按会话行定位团队）——列表补齐后全局视图读面闭环。
///
/// 口径登记（item 45 BE-2 / D-2，owner 拍板维持现状）：会话聚合含跨团队 grant 臂，
/// 其行 `teamId` 可能不在 `me.teams` 内——前端 join 不中统一回 `'—'`（'—' 语义 =
/// 标注不可解析，防探测口径，不区分原因、不泄露越界行归属）；不在聚合端点回填
/// teamName/tenantName（DTO 加字段须 bump PROTOCOL_VERSION，无必要）。维持现状并
/// 归档、无行为变更；设计依据：`E:/worker-targets/ownership-labeling/design.md`
/// §2.3 / §3.3 / §5 D-2。
#[derive(serde::Deserialize, Default)]
pub struct AggregateListQuery {
    pub mine_only: Option<bool>,
    pub limit: Option<u64>,
    pub before: Option<String>,
}

pub async fn list_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::extract::Query(q): axum::extract::Query<AggregateListQuery>,
) -> Response {
    use sea_orm::Condition;
    // ① 用户团队集（QA 补漏 D-1 终态门：alive_member_teams——死租户团队不产生
    // 聚合可见臂；原实现直用 team_members 原始行）
    let team_ids = match crate::context::alive_member_teams(&state, p.user_id).await {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // ② 各团队 manage_any 判定（team_access 每团队权限集——团队数个位数级）
    let mut manage_any_teams = Vec::new();
    for team in &team_ids {
        if let Ok(Some(access)) = state.authz.team_access(p.user_id, *team).await
            && access
                .perms
                .contains(auth::authz::perms::SESSION_MANAGE_ANY)
        {
            manage_any_teams.push(*team);
        }
    }
    let mine_only = q.mine_only.unwrap_or(false);
    // ③ 跨团队 session grants（QA 补漏 D-1：授权臂同按父租户终态过滤——
    // 死租户授权行不进聚合可见臂，与 load_session_ctx 的 404 漏斗同口径）
    let grant_ids = if mine_only {
        Vec::new()
    } else {
        match db_entities::grants::Entity::find()
            .filter(db_entities::grants::Column::SubjectId.eq(p.user_id))
            .filter(db_entities::grants::Column::ResourceType.eq("session"))
            .all(state.db.conn())
            .await
        {
            Ok(rows) => {
                let ids: Vec<Uuid> = rows.into_iter().map(|g| g.resource_id).collect();
                match alive_granted_session_ids(&state, ids).await {
                    Ok(v) => v,
                    Err(e) => return error_response(e, &new_trace_id()),
                }
            }
            Err(e) => return error_response(db_err(e), &new_trace_id()),
        }
    };
    // 无任何可见来源 → 空页（不发查询）
    if team_ids.is_empty() && grant_ids.is_empty() {
        return ok_json(wire::dto::Page::<wire::dto::SessionDto> {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    // ④ 可见性谓词（三臂 any）：
    //    manage_any 团队 → 全量 ∨ 成员团队内 (团队可见 ∨ own) ∨ grant 直达
    let mut any = Condition::any();
    if !manage_any_teams.is_empty() {
        any = any.add(db_entities::sessions::Column::TeamId.is_in(manage_any_teams));
    }
    if !team_ids.is_empty() {
        let member_inner = Condition::all()
            .add(db_entities::sessions::Column::TeamId.is_in(team_ids.clone()))
            .add(
                Condition::any()
                    .add(db_entities::sessions::Column::OwnerUserId.eq(p.user_id))
                    .add(db_entities::sessions::Column::Visibility.eq(1)),
            );
        any = any.add(member_inner);
    }
    if !grant_ids.is_empty() {
        any = any.add(db_entities::sessions::Column::Id.is_in(grant_ids));
    }
    let mut query = db_entities::sessions::Entity::find()
        // 方言分支收口 db-core::dialect（返工对照 WSL 发现 #5）
        .filter(db_core::dialect::ctx_origin_not_subagent(
            sea_orm::ConnectionTrait::get_database_backend(state.db.conn()),
        ))
        .filter(any)
        .order_by_desc(db_entities::sessions::Column::LastActiveAt)
        .limit(q.limit.unwrap_or(20).min(100));
    // 游标：RFC3339（空串归 None——列表游标契约同款）
    if let Some(before) = q
        .before
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        query = query.filter(
            db_entities::sessions::Column::LastActiveAt.lt(before.with_timezone(&chrono::Utc)),
        );
    }
    let rows = match query.all(state.db.conn()).await {
        Ok(rows) => rows,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    // 模型感知 thinking 回显（item 110 低项 1：effective 值与实际下发同源）
    let items: Vec<wire::dto::SessionDto> = session::to_dtos_with_models(&state.db, rows).await;
    let next_cursor = items.last().map(|d| d.last_active_at.clone());
    ok_json(wire::dto::Page { items, next_cursor })
}

/// QA 补漏 D-1：授权臂会话 id 集按父租户终态过滤（[`auth::authz::tenant_is_alive`]
/// 单一事实源）——死租户的 grant 直达行不进聚合可见臂。
async fn alive_granted_session_ids(
    state: &AppState,
    session_ids: Vec<Uuid>,
) -> Result<Vec<Uuid>, util::AppError> {
    if session_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sess_rows = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::Id.is_in(session_ids))
        .all(state.db.conn())
        .await
        .map_err(db_err)?;
    let tenant_ids: Vec<Uuid> = sess_rows.iter().map(|s| s.tenant_id).collect();
    let tenants = db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::Id.is_in(tenant_ids))
        .all(state.db.conn())
        .await
        .map_err(db_err)?;
    let alive: Vec<Uuid> = tenants
        .into_iter()
        .filter(auth::authz::tenant_is_alive)
        .map(|t| t.id)
        .collect();
    Ok(sess_rows
        .into_iter()
        .filter(|s| alive.contains(&s.tenant_id))
        .map(|s| s.id)
        .collect())
}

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
    let manage_any = !mine_only && ctx.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY);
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
    let Some(scope) = project_scope(&q.project_id) else {
        // 非法 project_id（非 UUID）→ 空列表（R-c：查询语义无匹配即空）
        return ok_json(wire::dto::Page::<wire::dto::SessionDto> {
            items: Vec::new(),
            next_cursor: None,
        });
    };
    match state
        .sessions
        .list_for_team(
            ctx.team_id,
            owner,
            grant_ids,
            scope,
            q.limit.unwrap_or(20).min(100),
            q.before,
        )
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
    /// 绑定供应商（批4a-v2 **必填**——缺失 422 / 无效异团队 404 防探测 / 停用零模型
    /// 1001 显式报错，解析链 v2 全链显式失败哲学）。
    #[serde(alias = "provider_id")]
    pub provider_id: String,
    /// 任务类型（批4a-v2 能力自动路由信号，受控五值；general = 不路由）。
    #[serde(default, alias = "task_type")]
    pub task_type: Option<String>,
    pub source: Option<i16>,
    /// 项目挂点（P2 决策①**必选**——新建会话必须挂项目）。指向不存在/异团队项目 →
    /// 404 防探测合并（QA R-b 定稿：不区分「不存在」与「不在本团队」）。
    #[serde(alias = "project_id")]
    pub project_id: String,
}

/// `?project_id=` 查询参数 → 过滤档（必选语义：全部/各项目两态）。`None` = 缺省全部；
/// `Some(None)` = 非法值（非 UUID）→ 空列表信号（R-c：列表过滤是查询语义，无匹配即空，
/// 不适用资源 404 防探测）；`Some(Some(scope))` = 过滤档。
/// 供应商挂点解析（批4a-v2 R-b 同款 404 防探测）：uuid 解析失败 / 供应商不存在 /
/// 异团队 → 404 同形（启用校验在读侧解析链 1001 显式报错——写侧只验归属存在性）。
async fn resolve_provider_mount(
    state: &AppState,
    tenant_id: Uuid,
    team_id: Uuid,
    raw: &str,
) -> Result<Uuid, Response> {
    let Ok(pid) = Uuid::parse_str(raw) else {
        return Err(error_response(util::AppError::NotFound, &new_trace_id()));
    };
    let ok = db_entities::llm_providers::Entity::find_by_id(pid)
        .filter(db_entities::llm_providers::Column::TeamId.eq(team_id))
        .filter(db_entities::llm_providers::Column::TenantId.eq(tenant_id))
        .one(state.db.conn())
        .await
        .map_err(|e| error_response(crate::routes::db_err(e), &new_trace_id()))?
        .is_some();
    if !ok {
        return Err(error_response(util::AppError::NotFound, &new_trace_id()));
    }
    Ok(pid)
}

fn project_scope(raw: &Option<String>) -> Option<session::ProjectScope> {
    match raw.as_deref() {
        None => Some(session::ProjectScope::All),
        Some(s) => Uuid::parse_str(s).ok().map(session::ProjectScope::Assigned),
    }
}

/// 项目挂点解析（R-b 防探测 404）：uuid 解析失败 / 项目不存在 / 项目不属目标团队
/// 一律 404 同形——不向客户端区分「不存在」与「不在本团队」。
async fn resolve_project_mount(
    state: &AppState,
    tenant_id: Uuid,
    team_id: Uuid,
    raw: &str,
) -> Result<Uuid, Response> {
    let Ok(pid) = Uuid::parse_str(raw) else {
        return Err(error_response(util::AppError::NotFound, &new_trace_id()));
    };
    let ok = db_entities::projects::Entity::find_by_id(pid)
        .filter(db_entities::projects::Column::TeamId.eq(team_id))
        .filter(db_entities::projects::Column::TenantId.eq(tenant_id))
        .one(state.db.conn())
        .await
        .map_err(|e| error_response(crate::routes::db_err(e), &new_trace_id()))?
        .is_some();
    if !ok {
        return Err(error_response(util::AppError::NotFound, &new_trace_id()));
    }
    Ok(pid)
}

/// 新建会话（组织基座 Task 4.4：路由 /api/teams/{team_id}/sessions）——归属
/// 即路径团队；门控 `session:create`。
pub async fn create(
    State(state): State<AppState>,
    ctx: crate::context::TeamCtx,
    axum::Json(body): axum::Json<SessionCreateBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SESSION_CREATE) {
        return resp;
    }
    let model_id = body
        .model_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok());
    let project_id =
        match resolve_project_mount(&state, ctx.tenant_id, ctx.team_id, &body.project_id).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    // 绑定供应商写侧（批4a-v2 R-b 同款 404 防探测）：providerId 指向不存在/异团队
    // 供应商 → 404 同形；解析链 v2 的停用/零模型 1001 显式报错在读侧（resolver）。
    let provider_id =
        match resolve_provider_mount(&state, ctx.tenant_id, ctx.team_id, &body.provider_id).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    // taskType（批4a-v2 自动路由信号）：受控五值校验（词表外 1001），general/缺省不路由
    if let Some(tt) = &body.task_type
        && !matches!(
            tt.as_str(),
            "complex" | "vision" | "compaction" | "simple" | "general"
        )
    {
        return error_response(
            util::AppError::Invalid(format!(
                "taskType \"{tt}\" 不在受控词表（允许：complex/vision/compaction/simple/general）"
            )),
            &new_trace_id(),
        );
    }
    let initial_settings = serde_json::json!({
        "providerId": provider_id.to_string(),
        "taskType": body.task_type.clone().unwrap_or_else(|| "general".into()),
    });
    match state
        .sessions
        .create(
            ctx.tenant_id,
            ctx.team_id,
            ctx.principal.user_id,
            body.title.as_deref(),
            model_id,
            body.source.unwrap_or(1),
            project_id,
            provider_id,
            Some(initial_settings),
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
    axum::Json(mut body): axum::Json<SessionPatch>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if let Err(resp) = sctx.require_write() {
        return resp;
    }
    // 项目换挂校验（R-b 防探测 404）：Some(目标)时目标项目须存在且属本会话所在团队；
    // None（缺失）= 不动挂点（必选语义下摘除已消失）。
    if let Some(target) = &body.project_id {
        let mount =
            match resolve_project_mount(&state, sctx.tenant_id, sctx.row.team_id, target).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
        body.project_id = Some(mount.to_string());
    }
    // 供应商绑定写侧（批4a R-b 同款 404）：settings.providerId 指向不存在/异团队
    // 供应商 → 404 防探测；写入保持 settings JSON 单一存储位（解析链读 JSON）。
    let supplier_probe = body
        .settings
        .as_ref()
        .and_then(|s| s.get("providerId"))
        .and_then(|v| v.as_str())
        .map(|pid| {
            (
                Uuid::parse_str(pid).unwrap_or_else(|_| Uuid::nil()),
                pid.to_string(),
            )
        });
    if let Some((probe_pid, _)) = supplier_probe {
        let supplier_ok = db_entities::llm_providers::Entity::find_by_id(probe_pid)
            .filter(db_entities::llm_providers::Column::TenantId.eq(sctx.tenant_id))
            .filter(db_entities::llm_providers::Column::TeamId.eq(sctx.row.team_id))
            .one(state.db.conn())
            .await
            .map(|v| v.is_some())
            .unwrap_or(false);
        if !supplier_ok {
            return error_response(util::AppError::NotFound, &new_trace_id());
        }
    }
    // B 期遗留根治桥（QA 回归格⑥）：前端 SessionSettingsPage 写 settings.modelId
    // （JSON 键），模型解析读列 model_id——双通道不同步即「选了不生效」。此处把
    // settings.modelId 投影到顶层 model_id，保证写通道与读通道一致（列为准）。
    if body.model_id.is_none() {
        let mid = body
            .settings
            .as_ref()
            .and_then(|s| s.get("modelId"))
            .and_then(|v| v.as_str())
            .map(String::from);
        body.model_id = mid;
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

/// 两段式删除退役（2026-12-20 owner 裁定：全平台删除一律硬删）：DELETE = 直达
/// 物理清除。`?purge=` 查询键保留解析（协议键名不动），语义恒等效——归档相不再
/// 存在，一次调用彻底删除。
#[derive(serde::Deserialize, Default)]
pub struct DeleteQuery {
    /// 契约兼容保留（原 QA-DEF-P2-11 直达清除键）：true/false 均物理删除。
    #[serde(default)]
    pub purge: bool,
}

pub async fn delete(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    Path(id): Path<Uuid>,
    axum::extract::Query(_q): axum::extract::Query<DeleteQuery>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // §4.2 删除 = 属主 ∨ `session:manage_any`（editor 授权不含删除——与写域分离）
    if let Err(resp) = sctx.require_delete() {
        return resp;
    }
    // 硬删：单调用物理清除（事件级联 + 派生行清理在 purge 内）
    match state.sessions.purge(sctx.tenant_id, id).await {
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
                    // G3 回放剥离（呈现面单点）：user 行文本中的附件元数据标记行
                    //（[附件 file …]——模型可见 fileId 暴露面，executor 注入）
                    // 不进用户气泡——实时气泡是乐观原文无该行，剥离后两态一致。
                    // 仅此 DTO 面：codec 行/框架历史投影/M-P1-5 恢复判据不受影响
                    //（模型可见面保真）；非 user 行零触碰（模型引用标记的正文
                    // 不误剥）。整行精确匹配才剥（agent 单源判定）。
                    text: strip_user_note_line(e.role, &e.text),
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

/// G3 回放剥离（呈现面单点）：user 行剥附件元数据标记行（[附件 file …]——
/// 模型可见 fileId 暴露面不出现在用户气泡）；纯标记行消息剥后为空 → None
///（前端只渲染附件区）。非 user 行零触碰；整行精确匹配才剥（agent 单源
/// [`agent::native_kernel::strip_attachment_note_lines`]，严格 UUID 判定）。
fn strip_user_note_line(role: Option<i16>, text: &Option<String>) -> Option<String> {
    if role != Some(transcript::EventRole::USER) {
        return text.clone();
    }
    let stripped =
        agent::native_kernel::strip_attachment_note_lines(text.as_deref().unwrap_or_default());
    (!stripped.is_empty()).then_some(stripped)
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
    p: &auth::authn::AuthPrincipal,
    session_id: Uuid,
) -> util::AppResult<()> {
    let ctx = load_session_ctx(state, p, session_id).await?;
    if ctx.can_read() {
        Ok(())
    } else {
        Err(util::AppError::Forbidden)
    }
}
