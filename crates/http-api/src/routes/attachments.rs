//! 附件/产物库只读端点（item 316 G7 / B-6 S1 + B-7 S2；addendum 定稿口径）。
//!
//! - **S1 `GET /api/attachments`**：附件库。可见集 = 本人臂（`owner=me ∧ 活租户成员`）
//!   ∪ 绑定臂（`attachments.session_id ∈ R(me)`）∪ 锚候选臂（`R(me)` 会话内 USER 的
//!   `MESSAGE|STEER` 标记行候选 ∩ `is_readable_by(me, admin=false)`）。三臂同 filters /
//!   同游标 `(created_at, id) < (c_ts, c_id)`；Arm O/B 各取 `limit+1`，Arm C 候选行
//!   按同一游标分批扫描、**先逐行可读判定再计数**直到凑满 `limit+1` 可读行（有界；
//!   安全评审 F-1）；三臂内存归并排序按 id 去重。
//! - **S2 `GET /api/sessions/{id}/attachments`**：会话附件。门 = `load_session_ctx`
//!   （404 不存在/死租户）+ `require_read`（403）；候选 = 绑定 `session_id=S` ∪ 该会话
//!   USER 标记行候选（同 Arm C 分批先可读判定再计数，F-1），逐行 `is_readable_by`
//!   （与 `GET /api/files/{id}` 同函数——不变式「列出 ⇒ 可下载」）。
//!
//! `R(me)` 是 `context::load_session_ctx(...).can_read()` 的精确 SQL 镜像（见
//! [`readable_session_predicate`]）：属主 ∪ 显式 grant viewer/editor ∪
//! `session:manage_any` 团队（`team_access` 单源，含租户创建者非成员臂）∧ 租户存活。
//! **不加** visibility（can_read 不含团队可见）、**不加** ctx_origin_not_subagent、
//! **不加** archived_at（sessions 硬删无此列）。平台管理员在 S1/S2 列表无旁路
//! （`is_platform_admin=false` 传参；`GET /api/files/{id}` 既有管理员直读不变——
//! 列表 ⊂ 直链，方向安全）。
//!
//! 信息暴露面（S-3）：DTO 不含 objectKey/URL/total；`sessionId/sessionTitle` 仅当
//! 绑定会话 ∈ R(me) 时填充（防探测）；`contextSession*` 仅可读会话填充且不接过滤；
//! 无 `COUNT(*)`；`q`/`session_id`/`scope` 只在已可见行集内收窄。
use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    ColumnTrait, Condition, DatabaseBackend, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    QueryTrait, Select,
};
use uuid::Uuid;
use wire::dto::{AttachmentDto, Page};

use crate::context::load_session_ctx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::routes::uploads::session_read_check;
use crate::state::{AppState, Auth};

use db_entities::attachments as att;
use db_entities::session_events as se;
use db_entities::sessions as sess;

/// 缺省页大小（设计 §4.2）。
const DEFAULT_LIMIT: u32 = 40;
/// 页大小上限（clamp 1..=200）。
const MAX_LIMIT: u32 = 200;
/// `q` 关键词最大字符数（>64 截断）。
const MAX_Q_CHARS: usize = 64;
/// 候选行分批扫描批大小下限（S1 Arm C / S2 Arm 2；安全评审 F-1）：候选行先逐行
/// 可读判定再计数，不再以 `limit+1` 先截断候选窗口——防不可读候选（会话写权者植入
/// 的未锚定上传标记行）把较旧的可读锚定行挤出窗口 / 使 nextCursor 提前 null。
const CANDIDATE_SCAN_BATCH_MIN: u64 = 64;
/// 候选扫描单请求上限（行数上限 / 批数上限——有界：候选集放大成本与安全评审 O-1
/// 同族登记；触达上限后的残余窗口仅在候选数远超上限时可达）。
const CANDIDATE_SCAN_MAX_ROWS: usize = 4096;
const CANDIDATE_SCAN_MAX_BATCHES: usize = 64;

// ---------------------------------------------------------------------------
// 请求解析
// ---------------------------------------------------------------------------

/// S1 查询参数（snake_case，与 sessions/providers 既有列表参数同风格）。
/// 全部按字符串收口后自行校验——非法 kind/origin/scope → 1001（统一信封），
/// 不走 axum Query 提取器默认纯文本 400。
#[derive(serde::Deserialize, Default)]
pub struct AttachmentListQuery {
    pub kind: Option<String>,
    pub origin: Option<String>,
    /// `<uuid>`（绑定会话精确过滤）| `none`（未关联）| 非法 → 空页（不区分存在性）
    pub session_id: Option<String>,
    pub q: Option<String>,
    /// 游标 `"<rfc3339>|<uuid>"`；非法忽略
    pub before: Option<String>,
    pub limit: Option<String>,
    /// `mine | shared | all`（缺省 all）；非法 → 1001
    pub scope: Option<String>,
}

/// S2 查询参数（无 `session_id` / `scope`）。
#[derive(serde::Deserialize, Default)]
pub struct SessionAttachmentListQuery {
    pub kind: Option<String>,
    pub origin: Option<String>,
    pub q: Option<String>,
    pub before: Option<String>,
    pub limit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Mine,
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingFilter {
    Any,
    Id(Uuid),
    Null,
    Invalid,
}

#[derive(Debug, Clone)]
struct CommonFilters {
    kind: Option<i16>,
    origin: Option<i16>,
    q_like: Option<String>,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: u64,
}

struct S1Query {
    common: CommonFilters,
    scope: Scope,
    binding: BindingFilter,
}

impl S1Query {
    fn parse(raw: &AttachmentListQuery) -> util::AppResult<Self> {
        Ok(Self {
            common: CommonFilters::parse(
                raw.kind.as_deref(),
                raw.origin.as_deref(),
                raw.q.as_deref(),
                raw.before.as_deref(),
                raw.limit.as_deref(),
            )?,
            scope: parse_scope(raw.scope.as_deref())?,
            binding: parse_binding(raw.session_id.as_deref()),
        })
    }

    fn apply_binding(&self, q: Select<att::Entity>) -> Select<att::Entity> {
        match self.binding {
            BindingFilter::Any | BindingFilter::Invalid => q,
            BindingFilter::Id(id) => q.filter(att::Column::SessionId.eq(id)),
            BindingFilter::Null => q.filter(att::Column::SessionId.is_null()),
        }
    }
}

impl CommonFilters {
    fn parse(
        kind: Option<&str>,
        origin: Option<&str>,
        q: Option<&str>,
        before: Option<&str>,
        limit: Option<&str>,
    ) -> util::AppResult<Self> {
        Ok(Self {
            kind: parse_kind(kind)?,
            origin: parse_origin(origin)?,
            q_like: parse_q(q),
            cursor: parse_cursor(before),
            limit: parse_limit(limit),
        })
    }

    /// 三臂共用的行过滤（kind/origin/q/游标）——只在已可见行集上收窄。
    fn apply(&self, backend: DatabaseBackend, mut sel: Select<att::Entity>) -> Select<att::Entity> {
        if let Some(kind) = self.kind {
            sel = sel.filter(att::Column::Kind.eq(kind));
        }
        if let Some(origin) = self.origin {
            sel = sel.filter(att::Column::Origin.eq(origin));
        }
        if let Some(pattern) = &self.q_like {
            // COALESCE 兜底未回填行；ESCAPE '\' 两方言一致（转义在 parse_q 内完成）；
            // 占位符形态随方言（见 q_like_sql）
            sel = sel.filter(Expr::cust_with_values(
                q_like_sql(backend),
                [pattern.clone()],
            ));
        }
        if let Some((ts, id)) = self.cursor {
            sel = sel.filter(keyset_before(ts, id));
        }
        sel
    }
}

/// 复合 keyset 游标条件 `(created_at, id) < (ts, id)`（DESC 翻页同序；请求游标
/// `before` 与候选分批循环内二次收窄共用同一形态）。
fn keyset_before(ts: DateTime<Utc>, id: Uuid) -> Condition {
    Condition::any().add(att::Column::CreatedAt.lt(ts)).add(
        Condition::all()
            .add(att::Column::CreatedAt.eq(ts))
            .add(att::Column::Id.lt(id)),
    )
}

fn parse_kind(raw: Option<&str>) -> util::AppResult<Option<i16>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => match s.parse::<i16>() {
            Ok(v) if (1..=3).contains(&v) => Ok(Some(v)),
            _ => Err(util::AppError::Invalid(format!(
                "非法 kind：{s}（合法值 1|2|3）"
            ))),
        },
    }
}

fn parse_origin(raw: Option<&str>) -> util::AppResult<Option<i16>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => match s.parse::<i16>() {
            Ok(v) if (0..=4).contains(&v) => Ok(Some(v)),
            _ => Err(util::AppError::Invalid(format!(
                "非法 origin：{s}（合法值 0..=4）"
            ))),
        },
    }
}

fn parse_scope(raw: Option<&str>) -> util::AppResult<Scope> {
    match raw
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "all" => Ok(Scope::All),
        "mine" => Ok(Scope::Mine),
        "shared" => Ok(Scope::Shared),
        other => Err(util::AppError::Invalid(format!(
            "非法 scope：{other}（合法值 mine|shared|all）"
        ))),
    }
}

fn parse_binding(raw: Option<&str>) -> BindingFilter {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => BindingFilter::Any,
        Some("none") => BindingFilter::Null,
        Some(s) => match Uuid::parse_str(s) {
            Ok(id) => BindingFilter::Id(id),
            Err(_) => BindingFilter::Invalid,
        },
    }
}

fn parse_limit(raw: Option<&str>) -> u64 {
    let n = raw
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_LIMIT);
    u64::from(n.clamp(1, MAX_LIMIT))
}

/// LIKE 转义（ESCAPE '\'）：转义 `\`、`%`、`_` 三个元字符。
fn esc_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// `q` 过滤 SQL 模板：`LOWER(COALESCE(display_name, object_key)) LIKE :pattern
/// ESCAPE '\\'`。sea-query `cust_with_values` 只认构建器自己的占位符形态
/// （SQLite `?` / PG `$1`，见 sea-query backend/query_builder.rs CustomWithExpr）——
/// 模板必须随方言取形，否则 PG 会原样下发 `?` 语法错（纯函数出口，单测锁定）。
fn q_like_sql(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => {
            "LOWER(COALESCE(display_name, object_key)) LIKE $1 ESCAPE '\\'"
        }
        DatabaseBackend::Sqlite => "LOWER(COALESCE(display_name, object_key)) LIKE ? ESCAPE '\\'",
        _ => unreachable!("MySQL 支持已下线（仅支持 sqlite/postgres）"),
    }
}

/// `q`：trim 后空串忽略；>64 字符截断；小写化 + LIKE 转义 → `%kw%`。
fn parse_q(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let truncated: String = s.chars().take(MAX_Q_CHARS).collect();
    Some(format!("%{}%", esc_like(&truncated.to_lowercase())))
}

/// 游标 `"<rfc3339>|<uuid>"`：任一段非法 → 整条忽略（同 sessions.rs 游标口径）。
fn parse_cursor(raw: Option<&str>) -> Option<(DateTime<Utc>, Uuid)> {
    let s = raw?.trim();
    let (ts, id) = s.split_once('|')?;
    let ts = DateTime::parse_from_rfc3339(ts.trim())
        .ok()?
        .with_timezone(&Utc);
    let id = Uuid::parse_str(id.trim()).ok()?;
    Some((ts, id))
}

// ---------------------------------------------------------------------------
// 可读会话集 R(me)：can_read 的精确 SQL 镜像（B-5）
// ---------------------------------------------------------------------------

/// `R(me)` 的 SQL 谓词（作用域：`sessions` 表）。
///
/// 逐项对齐 `context::load_session_ctx`（context.rs:281-339）的 `can_read()`：
/// - 租户存活：`s.tenant_id IN (SELECT id FROM tenants WHERE status = 1)`
///   （死租户 load_session_ctx 返回 NotFound → can_read 恒假）；
/// - 属主：`s.owner_user_id = me` → `SessionRelation::Owner`；
/// - 显式 grant viewer/editor：`EXISTS (grants g WHERE g.tenant_id = s.tenant_id
///   ∧ g.subject_type = 1 ∧ g.subject_id = me ∧ g.resource_type = 'session'
///   ∧ g.resource_id = s.id ∧ g.relation ∈ ('viewer','editor'))`（与
///   `authz::user_relation`/`held_relation_rank` 同字段同过滤）；
/// - `session:manage_any`：`s.team_id IN (:manage_any_teams)`（manage_any 团队集
///   由 [`manage_any_teams`] 经 `team_access` 单源算出，含租户创建者非成员臂）。
///
/// 严格镜像纪律（S-2 评审红线）：
/// - **不加 `visibility`**——`can_read` 没有「团队可见」分支（普通团队成员对他人
///   团队可见会话不可读）；
/// - **不加 `ctx_origin_not_subagent`**——`load_session_ctx` 对子代理子会话同权；
/// - **不加 `archived_at`**——sessions 硬删无此列（归档团队经 `team_access` →
///   `load_team` 返回 None 自然出 manage_any 臂，与 can_read 一致；属主臂不筛团队）。
fn readable_session_predicate(me: Uuid, manage_any_teams: &[Uuid]) -> Condition {
    let alive_tenants = db_entities::tenants::Entity::find()
        .select_only()
        .column(db_entities::tenants::Column::Id)
        .filter(db_entities::tenants::Column::Status.eq(1))
        .into_query();
    // 关联子查询：grants 行按 (tenant_id, resource_id) 与当前 sessions 行逐字段对齐
    let grants_exists = db_entities::grants::Entity::find()
        .select_only()
        .column(db_entities::grants::Column::Id)
        .filter(
            Expr::col((
                db_entities::grants::Entity,
                db_entities::grants::Column::TenantId,
            ))
            .equals((sess::Entity, sess::Column::TenantId)),
        )
        .filter(db_entities::grants::Column::SubjectType.eq(auth::authz::SUBJECT_TYPE_USER))
        .filter(db_entities::grants::Column::SubjectId.eq(me))
        .filter(db_entities::grants::Column::ResourceType.eq("session"))
        .filter(
            Expr::col((
                db_entities::grants::Entity,
                db_entities::grants::Column::ResourceId,
            ))
            .equals((sess::Entity, sess::Column::Id)),
        )
        .filter(
            db_entities::grants::Column::Relation
                .is_in([auth::authz::RELATION_VIEWER, auth::authz::RELATION_EDITOR]),
        )
        .into_query();
    let mut arms =
        Condition::any().add(Expr::col((sess::Entity, sess::Column::OwnerUserId)).eq(me));
    if !manage_any_teams.is_empty() {
        arms = arms
            .add(Expr::col((sess::Entity, sess::Column::TeamId)).is_in(manage_any_teams.to_vec()));
    }
    arms = arms.add(Expr::exists(grants_exists));
    Condition::all()
        .add(Expr::col((sess::Entity, sess::Column::TenantId)).in_subquery(alive_tenants))
        .add(arms)
}

/// `R(me)` 子查询（`SELECT s.id FROM sessions s WHERE <R 谓词>`）——Arm B 绑定臂、
/// Arm C 候选扫描与页内会话名可读门控共用同一构造。
fn readable_sessions_subquery(
    me: Uuid,
    manage_any_teams: &[Uuid],
) -> sea_orm::sea_query::SelectStatement {
    sess::Entity::find()
        .select_only()
        .column(sess::Column::Id)
        .filter(readable_session_predicate(me, manage_any_teams))
        .into_query()
}

/// 存活成员租户集（OwnArm 的租户门）：`alive_member_teams`（成员团队 ∧ 父租户存活）
/// → 团队行的 `tenant_id` 去重。
async fn alive_member_tenants(
    state: &AppState,
    member_teams: &[Uuid],
) -> util::AppResult<Vec<Uuid>> {
    if member_teams.is_empty() {
        return Ok(Vec::new());
    }
    let teams = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::Id.is_in(member_teams.to_vec()))
        .all(state.db.conn())
        .await
        .map_err(db_err)?;
    let mut out: Vec<Uuid> = Vec::new();
    for t in teams {
        if !out.contains(&t.tenant_id) {
            out.push(t.tenant_id);
        }
    }
    Ok(out)
}

/// `manage_any` 团队集（R 谓词 `s.team_id IN (:manage_any_teams)` 的取值）：
/// 候选 = `alive_member_teams(me)` ∪「`tenants.created_by = me ∧ status = 1` 的
/// 租户下未归档团队」（`load_team` 仅对团队成员或租户创建者合并 perms——候选完备），
/// 逐候选 `team_access(me, t).perms.contains(SESSION_MANAGE_ANY)`（`team_access`
/// 单源：archived 团队/死租户在 `load_team` 内返回 None 自然排除；30s 缓存与
/// `load_session_ctx` 同源）。
async fn manage_any_teams(
    state: &AppState,
    me: Uuid,
    member_teams: &[Uuid],
) -> util::AppResult<Vec<Uuid>> {
    let mut candidates: Vec<Uuid> = member_teams.to_vec();
    let creator_tenant_ids: Vec<Uuid> = db_entities::tenants::Entity::find()
        .filter(db_entities::tenants::Column::CreatedBy.eq(me))
        .filter(db_entities::tenants::Column::Status.eq(1))
        .all(state.db.conn())
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|t| t.id)
        .collect();
    if !creator_tenant_ids.is_empty() {
        let teams = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.is_in(creator_tenant_ids))
            .filter(db_entities::teams::Column::ArchivedAt.is_null())
            .all(state.db.conn())
            .await
            .map_err(db_err)?;
        for t in teams {
            if !candidates.contains(&t.id) {
                candidates.push(t.id);
            }
        }
    }
    let mut out = Vec::new();
    for team in candidates {
        if let Some(access) = state.authz.team_access(me, team).await?
            && access
                .perms
                .contains(auth::authz::perms::SESSION_MANAGE_ANY)
        {
            out.push(team);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// S1：GET /api/attachments
// ---------------------------------------------------------------------------

pub async fn list_mine(
    State(state): State<AppState>,
    Auth(p): Auth,
    Query(raw): Query<AttachmentListQuery>,
) -> Response {
    if state.artifacts.is_none() {
        return error_response(
            util::AppError::Invalid("本节点未装配 attachments 能力".into()),
            &new_trace_id(),
        );
    }
    let parsed = match S1Query::parse(&raw) {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    // 非法 session_id（非 UUID 且非 none）→ 空页（查询语义无匹配；kind/origin/scope
    // 校验已先行，非法参数仍 1001）
    if parsed.binding == BindingFilter::Invalid {
        return ok_json(empty_page());
    }
    match list_mine_inner(&state, &p, &parsed).await {
        Ok(page) => ok_json(page),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

async fn list_mine_inner(
    state: &AppState,
    p: &auth::authn::AuthPrincipal,
    q: &S1Query,
) -> util::AppResult<Page<AttachmentDto>> {
    let me = p.user_id;
    let fetch_n = q.common.limit + 1;
    let member_teams = crate::context::alive_member_teams(state, me).await?;
    let alive_tenants = alive_member_tenants(state, &member_teams).await?;
    let manage_any = manage_any_teams(state, me, &member_teams).await?;

    let mut rows: Vec<att::Model> = Vec::new();
    // Arm C 命中行 → 候选来源会话（仅用于 contextSession* 展示；∈ R 由构造保证）
    let mut context_of: HashMap<Uuid, Uuid> = HashMap::new();

    // ---- Arm O：本人臂（owner=me ∧ tenant ∈ aliveMemberTenants） ----
    if q.scope != Scope::Shared && !alive_tenants.is_empty() {
        let sel = att::Entity::find()
            .filter(att::Column::OwnerUserId.eq(me))
            .filter(att::Column::TenantId.is_in(alive_tenants.clone()));
        let backend = state.db.backend();
        let sel = q.apply_binding(q.common.apply(backend, sel));
        let sel = sel
            .order_by_desc(att::Column::CreatedAt)
            .order_by_desc(att::Column::Id)
            .limit(fetch_n);
        rows.extend(sel.all(state.db.conn()).await.map_err(db_err)?);
    }

    // ---- Arm B（绑定臂）/ Arm C（锚候选臂）：仅 scope ∈ {shared, all} ----
    if q.scope != Scope::Mine {
        // Arm B：attachments.session_id ∈ R(me)
        {
            let r_sub = readable_sessions_subquery(me, &manage_any);
            let sel = att::Entity::find()
                .filter(Expr::col((att::Entity, att::Column::SessionId)).in_subquery(r_sub));
            let mut sel = q.apply_binding(q.common.apply(state.db.backend(), sel));
            if q.scope == Scope::Shared {
                sel = sel.filter(att::Column::OwnerUserId.ne(me));
            }
            let sel = sel
                .order_by_desc(att::Column::CreatedAt)
                .order_by_desc(att::Column::Id)
                .limit(fetch_n);
            rows.extend(sel.all(state.db.conn()).await.map_err(db_err)?);
        }

        // Arm C：R 内会话 USER 的 MESSAGE|STEER 标记行候选 → 行取数 → is_readable_by
        //（安全评审 F-1：候选行按 (created_at, id) DESC 游标分批扫描，先逐行可读判定
        // 再计数，凑满 limit+1 个可读行（或候选耗尽/触达扫描上限）才停——不再以
        // `.limit(limit+1)` 先截断候选窗口，防不可读候选（会话写权者植入的未锚定上传
        // 标记行）把较旧的可读锚定行挤出窗口 / 使 nextCursor 提前 null）。
        let cand_map = anchor_candidate_map(state, me, &manage_any).await?;
        if !cand_map.is_empty() {
            let cand_ids: Vec<Uuid> = cand_map.keys().copied().collect();
            let artifacts = state
                .artifacts
                .clone()
                .ok_or_else(|| util::AppError::Invalid("本节点未装配 attachments 能力".into()))?;
            let check = session_read_check(state, p);
            let batch_size = std::cmp::max(fetch_n, CANDIDATE_SCAN_BATCH_MIN);
            let mut batch_cursor = q.common.cursor;
            let mut kept: u64 = 0;
            let mut scanned: usize = 0;
            for _batch in 0..CANDIDATE_SCAN_MAX_BATCHES {
                if kept >= fetch_n || scanned >= CANDIDATE_SCAN_MAX_ROWS {
                    break;
                }
                let r_sub = readable_sessions_subquery(me, &manage_any);
                let sel = att::Entity::find()
                    .filter(att::Column::Id.is_in(cand_ids.clone()))
                    // 绑定会话 ∈ R 的行由 Arm B 覆盖（绑定短路语义下二者同权）
                    .filter(Condition::any().add(att::Column::SessionId.is_null()).add(
                        Expr::col((att::Entity, att::Column::SessionId)).not_in_subquery(r_sub),
                    ));
                let mut sel = q.apply_binding(q.common.apply(state.db.backend(), sel));
                if q.scope == Scope::Shared {
                    sel = sel.filter(att::Column::OwnerUserId.ne(me));
                }
                if let Some((ts, id)) = batch_cursor {
                    sel = sel.filter(keyset_before(ts, id));
                }
                let sel = sel
                    .order_by_desc(att::Column::CreatedAt)
                    .order_by_desc(att::Column::Id)
                    .limit(batch_size);
                let batch = sel.all(state.db.conn()).await.map_err(db_err)?;
                let batch_len = batch.len() as u64;
                let mut last_cursor: Option<(DateTime<Utc>, Uuid)> = None;
                for row in batch {
                    last_cursor = Some((row.created_at, row.id));
                    scanned += 1;
                    // Arm O 已覆盖的本人行（tenant ∈ aliveMemberTenants）跳过——不重复
                    // 调判定；本人但 tenant ∉ aliveMemberTenants（离队/租户创建者非成员）
                    // 且锚在其可读会话的行保留：走 is_associated_with_readable_session
                    // 的协作臂关联判定列出（addendum §1.6 方向二完备性；死租户锚的
                    // session_ids_of_row 只在附件租户内反查，无 R 会话 → 不列）。
                    if row.owner_user_id == me && alive_tenants.contains(&row.tenant_id) {
                        continue;
                    }
                    // 逐行可读判定单源：非本人行 = is_readable_by（与 GET /api/files/{id}
                    // 同函数；admin=false 平台管理员不经列表旁路）；本人但 OwnArm 未覆盖
                    // 的行 = 协作臂关联判定（∃ 可读归属会话——含属主直通短路会把死租户锚
                    // 行错误上浮，故走 is_associated_with_readable_session）。
                    let readable = if row.owner_user_id == me {
                        artifacts
                            .is_associated_with_readable_session(&row, &check)
                            .await?
                    } else {
                        artifacts.is_readable_by(me, false, &row, &check).await?
                    };
                    if readable {
                        if let Some(ctx_sid) = cand_map.get(&row.id) {
                            context_of.insert(row.id, *ctx_sid);
                        }
                        rows.push(row);
                        kept += 1;
                        if kept >= fetch_n {
                            break;
                        }
                    }
                }
                if batch_len < batch_size || kept >= fetch_n {
                    break;
                }
                match last_cursor {
                    Some(c) => batch_cursor = Some(c),
                    None => break,
                }
            }
        }
    }

    // ---- 归并：created_at DESC, id DESC；按 id 去重；取前 limit ----
    rows.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    let mut seen: HashSet<Uuid> = HashSet::new();
    rows.retain(|m| seen.insert(m.id));
    let truncated = rows.len() as u64 > q.common.limit;
    let page_rows: Vec<att::Model> = rows.into_iter().take(q.common.limit as usize).collect();
    let next_cursor = if truncated {
        page_rows
            .last()
            .map(|m| format!("{}|{}", m.created_at.to_rfc3339(), m.id))
    } else {
        None
    };

    // ---- 页内会话字段可读门控（防探测：仅 ∈ R 的会话填充 id/title/teamId） ----
    let mut wanted: Vec<Uuid> = Vec::new();
    for m in &page_rows {
        if let Some(sid) = m.session_id
            && !wanted.contains(&sid)
        {
            wanted.push(sid);
        }
        if let Some(cid) = context_of.get(&m.id)
            && !wanted.contains(cid)
        {
            wanted.push(*cid);
        }
    }
    let readable_sessions: HashMap<Uuid, sess::Model> = if wanted.is_empty() {
        HashMap::new()
    } else {
        sess::Entity::find()
            .filter(sess::Column::Id.is_in(wanted))
            .filter(readable_session_predicate(me, &manage_any))
            .all(state.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|s| (s.id, s))
            .collect()
    };

    let items: Vec<AttachmentDto> = page_rows
        .iter()
        .map(|m| {
            let bound = m.session_id.and_then(|sid| readable_sessions.get(&sid));
            let ctx = context_of
                .get(&m.id)
                .and_then(|cid| readable_sessions.get(cid));
            dto_of(
                m,
                m.team_id.or(bound.map(|s| s.team_id)),
                bound.map(|s| s.id),
                bound.and_then(|s| s.title.clone()),
                ctx.map(|s| s.id),
                ctx.and_then(|s| s.title.clone()),
            )
        })
        .collect();
    Ok(Page { items, next_cursor })
}

/// Arm C 候选扫描：`R(me)` 会话内 USER 的 `MESSAGE|STEER` 行（与
/// `session_ids_of_row` 同一 `ANCHOR_SCAN_KINDS` 常量单源）且 text 含
/// `[附件 file ` 的那批行 → `attachment_note_ids` 严格整行解析 → 附件 id →
/// 候选来源会话（多会话命中取 session_id 字典序最小者，确定性）。
/// 只投影 `(session_id, text)`，不碰大 `meta` 列。
async fn anchor_candidate_map(
    state: &AppState,
    me: Uuid,
    manage_any_teams: &[Uuid],
) -> util::AppResult<HashMap<Uuid, Uuid>> {
    let r_sub = readable_sessions_subquery(me, manage_any_teams);
    let rows: Vec<(Uuid, Option<String>)> = se::Entity::find()
        .select_only()
        .column(se::Column::SessionId)
        .column(se::Column::Text)
        .filter(Expr::col((se::Entity, se::Column::SessionId)).in_subquery(r_sub))
        .filter(se::Column::Kind.is_in(attachments::artifact::ANCHOR_SCAN_KINDS))
        .filter(se::Column::Role.eq(transcript::EventRole::USER))
        .filter(se::Column::Text.like("%[附件 file %"))
        .order_by_asc(se::Column::SessionId)
        .order_by_asc(se::Column::Ordinal)
        .into_tuple()
        .all(state.db.conn())
        .await
        .map_err(db_err)?;
    let mut map: HashMap<Uuid, Uuid> = HashMap::new();
    for (sid, text) in rows {
        let Some(text) = text else { continue };
        for id in agent::native_kernel::attachment_note_ids(&text) {
            map.entry(id)
                .and_modify(|cur| {
                    if sid < *cur {
                        *cur = sid;
                    }
                })
                .or_insert(sid);
        }
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// S2：GET /api/sessions/{id}/attachments
// ---------------------------------------------------------------------------

pub async fn list_session_attachments(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
    Query(raw): Query<SessionAttachmentListQuery>,
) -> Response {
    let sctx = match load_session_ctx(&state, &p, id).await {
        Ok(c) => c,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if let Err(resp) = sctx.require_read() {
        return resp;
    }
    let Some(artifacts) = state.artifacts.clone() else {
        return error_response(
            util::AppError::Invalid("本节点未装配 attachments 能力".into()),
            &new_trace_id(),
        );
    };
    let common = match CommonFilters::parse(
        raw.kind.as_deref(),
        raw.origin.as_deref(),
        raw.q.as_deref(),
        raw.before.as_deref(),
        raw.limit.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    match list_session_inner(&state, &p, &sctx, &artifacts, &common, id).await {
        Ok(page) => ok_json(page),
        Err(e) => error_response(e, &new_trace_id()),
    }
}

async fn list_session_inner(
    state: &AppState,
    p: &auth::authn::AuthPrincipal,
    sctx: &crate::context::SessionCtx,
    artifacts: &attachments::artifact::ArtifactService,
    common: &CommonFilters,
    sid: Uuid,
) -> util::AppResult<Page<AttachmentDto>> {
    let me = p.user_id;
    let fetch_n = common.limit + 1;
    let mut rows: Vec<att::Model> = Vec::new();

    // Arm 1：绑定行（session_id = S）——门已保证 can_read(S)，绑定短路即读权
    {
        let sel = att::Entity::find().filter(att::Column::SessionId.eq(sid));
        let sel = common.apply(state.db.backend(), sel);
        let sel = sel
            .order_by_desc(att::Column::CreatedAt)
            .order_by_desc(att::Column::Id)
            .limit(fetch_n);
        rows.extend(sel.all(state.db.conn()).await.map_err(db_err)?);
    }

    // Arm 2：会话内 USER 标记行候选（kind ∈ ANCHOR_SCAN_KINDS 单源）→ 逐行可读判定
    //（安全评审 F-1：与 S1 Arm C 同型——按 (created_at, id) DESC 游标分批扫描，
    // 先逐行可读判定再计数，凑满 limit+1 可读行或候选耗尽/触达上限才停）
    {
        let texts: Vec<Option<String>> = se::Entity::find()
            .select_only()
            .column(se::Column::Text)
            .filter(se::Column::SessionId.eq(sid))
            .filter(se::Column::Kind.is_in(attachments::artifact::ANCHOR_SCAN_KINDS))
            .filter(se::Column::Role.eq(transcript::EventRole::USER))
            .filter(se::Column::Text.like("%[附件 file %"))
            .order_by_asc(se::Column::Ordinal)
            .into_tuple()
            .all(state.db.conn())
            .await
            .map_err(db_err)?;
        let mut cand_ids: Vec<Uuid> = Vec::new();
        for text in texts.into_iter().flatten() {
            for id in agent::native_kernel::attachment_note_ids(&text) {
                if !cand_ids.contains(&id) {
                    cand_ids.push(id);
                }
            }
        }
        if !cand_ids.is_empty() {
            let check = session_read_check(state, p);
            let batch_size = std::cmp::max(fetch_n, CANDIDATE_SCAN_BATCH_MIN);
            let mut batch_cursor = common.cursor;
            let mut kept: u64 = 0;
            let mut scanned: usize = 0;
            for _batch in 0..CANDIDATE_SCAN_MAX_BATCHES {
                if kept >= fetch_n || scanned >= CANDIDATE_SCAN_MAX_ROWS {
                    break;
                }
                let sel = att::Entity::find()
                    .filter(att::Column::Id.is_in(cand_ids.clone()))
                    // 绑定 S 的行已由 Arm 1 覆盖（session_id NULL 或 ≠ S 才留 Arm 2）
                    .filter(
                        Condition::any()
                            .add(att::Column::SessionId.is_null())
                            .add(att::Column::SessionId.ne(sid)),
                    );
                let mut sel = common.apply(state.db.backend(), sel);
                if let Some((ts, id)) = batch_cursor {
                    sel = sel.filter(keyset_before(ts, id));
                }
                let sel = sel
                    .order_by_desc(att::Column::CreatedAt)
                    .order_by_desc(att::Column::Id)
                    .limit(batch_size);
                let batch = sel.all(state.db.conn()).await.map_err(db_err)?;
                let batch_len = batch.len() as u64;
                let mut last_cursor: Option<(DateTime<Utc>, Uuid)> = None;
                for row in batch {
                    last_cursor = Some((row.created_at, row.id));
                    scanned += 1;
                    // 单源可读判定（与 GET /api/files/{id} 同函数）：本人/管理员直通；
                    // 协作者沿锚/绑定查找可读会话（G2 后非图上传与 STEER 附件亦放行）；
                    // 伪造标记行/非协作者/跨租户锚 false → 不列
                    if artifacts
                        .is_readable_by(me, p.is_platform_admin, &row, &check)
                        .await?
                    {
                        rows.push(row);
                        kept += 1;
                        if kept >= fetch_n {
                            break;
                        }
                    }
                }
                if batch_len < batch_size || kept >= fetch_n {
                    break;
                }
                match last_cursor {
                    Some(c) => batch_cursor = Some(c),
                    None => break,
                }
            }
        }
    }

    rows.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    let mut seen: HashSet<Uuid> = HashSet::new();
    rows.retain(|m| seen.insert(m.id));
    let truncated = rows.len() as u64 > common.limit;
    let page_rows: Vec<att::Model> = rows.into_iter().take(common.limit as usize).collect();
    let next_cursor = if truncated {
        page_rows
            .last()
            .map(|m| format!("{}|{}", m.created_at.to_rfc3339(), m.id))
    } else {
        None
    };

    // S2 语境：门保证 S 可读 → 全部行 sessionId=S / sessionTitle=S.title；
    // contextSession* 不填（等同 S）。
    let title = sctx.row.title.clone();
    let team = sctx.row.team_id;
    let items: Vec<AttachmentDto> = page_rows
        .iter()
        .map(|m| {
            dto_of(
                m,
                m.team_id.or(Some(team)),
                Some(sid),
                title.clone(),
                None,
                None,
            )
        })
        .collect();
    Ok(Page { items, next_cursor })
}

// ---------------------------------------------------------------------------
// DTO 投影
// ---------------------------------------------------------------------------

fn empty_page() -> Page<AttachmentDto> {
    Page {
        items: Vec::new(),
        next_cursor: None,
    }
}

/// sha256 32B → 64 hex（本地小函数，免引 hex 依赖）。
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 行 → AttachmentDto（投影单源）。`team_id`/`session_*`/`context_*` 由调用方按
/// 可读门控后的会话信息传入。
fn dto_of(
    m: &att::Model,
    team_id: Option<Uuid>,
    session_id: Option<Uuid>,
    session_title: Option<String>,
    context_session_id: Option<Uuid>,
    context_session_title: Option<String>,
) -> AttachmentDto {
    AttachmentDto {
        id: m.id.to_string(),
        kind: i32::from(m.kind),
        mime: m.mime.clone(),
        size: m.size,
        filename: attachments::artifact::display_name_of(m),
        digest: hex_encode(&m.digest),
        created_at: m.created_at.to_rfc3339(),
        tenant_id: m.tenant_id.to_string(),
        team_id: team_id.map(|v| v.to_string()),
        session_id: session_id.map(|v| v.to_string()),
        session_title,
        origin: i32::from(m.origin),
        owner_user_id: m.owner_user_id.to_string(),
        context_session_id: context_session_id.map(|v| v.to_string()),
        context_session_title,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_like_sql_uses_backend_placeholder() {
        assert!(q_like_sql(DatabaseBackend::Sqlite).contains("LIKE ? ESCAPE"));
        assert!(q_like_sql(DatabaseBackend::Postgres).contains("LIKE $1 ESCAPE"));
        assert!(
            q_like_sql(DatabaseBackend::Sqlite)
                .contains("LOWER(COALESCE(display_name, object_key))")
        );
    }

    /// 方言渲染锁：`cust_with_values` 模板的占位符必须与后端构建器同形——
    /// SQLite 渲染 `LIKE ?`、PG 渲染 `LIKE $1`，各绑一个值（防 PG 原样下发 `?` 语法错）。
    #[test]
    fn q_like_expr_renders_backend_placeholder_and_binds_single_value() {
        use sea_orm::sea_query::{PostgresQueryBuilder, Query, SqliteQueryBuilder};
        for backend in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
            let mut sel = Query::select();
            sel.expr(Expr::cust_with_values(
                q_like_sql(backend),
                [String::from("%foo%")],
            ));
            let (sql, values) = match backend {
                DatabaseBackend::Postgres => sel.build(PostgresQueryBuilder),
                _ => sel.build(SqliteQueryBuilder),
            };
            assert_eq!(values.0.len(), 1, "恰绑一个 pattern 值：{sql}");
            match backend {
                DatabaseBackend::Postgres => {
                    assert!(
                        sql.contains("LIKE $1 ESCAPE '\\'"),
                        "PG 编号占位符渲染：{sql}"
                    )
                }
                _ => {
                    assert!(
                        sql.contains("LIKE ? ESCAPE '\\'"),
                        "SQLite ? 占位符渲染：{sql}"
                    )
                }
            }
        }
    }

    #[test]
    fn parse_filters_validate_kind_origin_scope() {
        assert_eq!(parse_kind(None).ok(), Some(None));
        assert_eq!(parse_kind(Some("1")).ok(), Some(Some(1)));
        assert!(parse_kind(Some("0")).is_err());
        assert!(parse_kind(Some("4")).is_err());
        assert!(parse_kind(Some("x")).is_err());
        assert_eq!(parse_origin(Some("0")).ok(), Some(Some(0)));
        assert_eq!(parse_origin(Some("4")).ok(), Some(Some(4)));
        assert!(parse_origin(Some("5")).is_err());
        assert_eq!(parse_scope(None).ok(), Some(Scope::All));
        assert_eq!(parse_scope(Some("mine")).ok(), Some(Scope::Mine));
        assert_eq!(parse_scope(Some("shared")).ok(), Some(Scope::Shared));
        assert!(parse_scope(Some("bogus")).is_err());
        assert_eq!(parse_limit(Some("0")), 1, "clamp 下界");
        assert_eq!(parse_limit(Some("999")), u64::from(MAX_LIMIT), "clamp 上界");
        assert_eq!(parse_limit(None), u64::from(DEFAULT_LIMIT));
    }

    #[test]
    fn parse_q_escapes_like_wildcards_and_truncates() {
        let p = parse_q(Some("100%_a\\b")).unwrap_or_default();
        assert_eq!(p, "%100\\%\\_a\\\\b%", "转义 \\ % _");
        assert_eq!(parse_q(Some("   ")), None, "空串忽略");
        let long = "x".repeat(100);
        let p = parse_q(Some(&long)).unwrap_or_default();
        assert_eq!(p.chars().filter(|c| *c == 'x').count(), 64, ">64 截断");
    }

    #[test]
    fn parse_cursor_requires_both_segments() {
        let id = Uuid::now_v7();
        let ts = "2027-01-01T00:00:00Z";
        let c = parse_cursor(Some(&format!("{ts}|{id}")));
        assert!(c.is_some(), "合法复合游标");
        assert!(parse_cursor(Some("not-a-cursor")).is_none());
        assert!(parse_cursor(Some(&format!("{ts}|not-uuid"))).is_none());
        assert!(parse_cursor(Some(&format!("bad|{id}"))).is_none());
    }

    #[test]
    fn parse_binding_distinguishes_none_uuid_invalid() {
        let id = Uuid::now_v7();
        assert_eq!(parse_binding(None), BindingFilter::Any);
        assert_eq!(parse_binding(Some("none")), BindingFilter::Null);
        assert_eq!(parse_binding(Some(&id.to_string())), BindingFilter::Id(id));
        assert_eq!(parse_binding(Some("nope")), BindingFilter::Invalid);
    }
}
