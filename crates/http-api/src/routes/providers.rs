//! 模型域管理端点：llm_providers / llm_models CRUD + probe（§4.1 模型行）。
//! api_key 经 KeyProvider 现场加密入库（AES-GCM 信封，AAD 绑定行身份）；响应只回
//! key_suffix（末 5 位）。probe 为本任务本地实现（契约 E 无 provider 探测原语，
//! reqwest 直连 /models——探测入口不依赖内核，按 deviations 登记口径）。
use axum::extract::{Path, State};
use axum::response::Response;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};
use uuid::Uuid;
use wire::dto::{ModelDto, ProbeResult, ProviderDto};

use crate::context::{
    ResourceAction, ResourceType, TeamCtx, can_list_resource_row, can_use_resource,
};
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id};
use crate::routes::db_err;
use crate::state::AppState;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBody {
    /// create 必填；PATCH 语义为部分更新（空串即忽略该字段）
    #[serde(default)]
    pub name: String,
    /// create 必填；PATCH 忽略
    #[serde(default)]
    pub protocol: i16,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 行级关系信号（TC-PV-02 契约）：属主 → "owner"；grants editor/viewer → 同名；
/// 其余（团队可见但无授权）→ ""。manage 码面由按钮显隐单独判，不混入本字段。
async fn provider_row_relation(
    state: &AppState,
    ctx: &TeamCtx,
    owner_user_id: Uuid,
    provider_id: Uuid,
) -> String {
    if owner_user_id == ctx.principal.user_id {
        return "owner".into();
    }
    state
        .authz
        .user_relation(
            ctx.tenant_id,
            ctx.principal.user_id,
            "provider",
            provider_id,
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// GET /api/providers（QA-DEF-P3-GLOBALVIEW 二期）：跨团队聚合列表——用户所在
/// 团队集 × 行级可见性（TEAM ∨ own ∨ 团队 manage ∨ grant；member 谓词限定在
/// 用户团队集内）。行内 teamId 标注归属（前端 join 团队名；单团队隐藏——owner
/// 裁定数据驱动显隐）。写路径行级重估（PATCH/DELETE /api/providers/{id}）随二期
/// 细化批次交付。
#[derive(serde::Deserialize, Default)]
pub struct AggregateProviderListQuery {
    pub limit: Option<u64>,
}

pub async fn list_providers_aggregate(
    State(state): State<AppState>,
    crate::state::Auth(p): crate::state::Auth,
    axum::extract::Query(q): axum::extract::Query<AggregateProviderListQuery>,
) -> Response {
    let (member_teams, manage_teams) = match crate::context::member_and_manage_teams(
        &state,
        p.user_id,
        auth::authz::perms::PROVIDER_MANAGE,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return error_response(e, &new_trace_id()),
    };
    if member_teams.is_empty() {
        return ok_json(wire::dto::Page::<wire::dto::ProviderDto> {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let rows = match db_entities::llm_providers::Entity::find()
        .filter(db_entities::llm_providers::Column::TeamId.is_in(member_teams.clone()))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => rows,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let mut items = Vec::with_capacity(rows.len());
    for m in rows {
        // 行级可见性（GLOBALVIEW 口径）：TEAM ∨ own ∨ 管理团队行 ∨ grant
        let visible = m.visibility == db_entities::sessions::VISIBILITY_TEAM
            || m.owner_user_id == p.user_id
            || manage_teams.contains(&m.team_id)
            || state
                .authz
                .user_relation(m.tenant_id, p.user_id, "provider", m.id)
                .await
                .map(|g| g.is_some())
                .unwrap_or(false);
        if !visible {
            continue;
        }
        let my_relation = if m.owner_user_id == p.user_id {
            "owner".to_string()
        } else {
            state
                .authz
                .user_relation(m.tenant_id, p.user_id, "provider", m.id)
                .await
                .map(|g| g.map(|x| x.as_str().to_string()).unwrap_or_default())
                .unwrap_or_default()
        };
        items.push(ProviderDto {
            id: m.id.to_string(),
            team_id: m.team_id.to_string(),
            name: m.name,
            protocol: i32::from(m.protocol),
            base_url: m.base_url,
            key_suffix: m.key_suffix.unwrap_or_default(),
            enabled: m.enabled,
            my_relation,
            owner_user_id: m.owner_user_id.to_string(),
            visibility: i32::from(m.visibility),
        });
    }
    let _ = q;
    ok_json(wire::dto::Page {
        items,
        next_cursor: None,
    })
}

pub async fn list_providers(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_READ) {
        return resp;
    }
    match db_entities::llm_providers::Entity::find()
        .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => {
            // §4.1 查看行级面：团队可见行放行；私有行属主 / 有授权 / `*:manage` 放行
            let mut items = Vec::with_capacity(rows.len());
            for m in rows {
                match can_list_resource_row(
                    &state,
                    &ctx,
                    ResourceType::Provider,
                    m.id,
                    m.owner_user_id,
                    m.visibility,
                )
                .await
                {
                    Ok(true) => {
                        let my_relation =
                            provider_row_relation(&state, &ctx, m.owner_user_id, m.id).await;
                        items.push(ProviderDto {
                            id: m.id.to_string(),
                            team_id: m.team_id.to_string(),
                            name: m.name,
                            protocol: i32::from(m.protocol),
                            base_url: m.base_url,
                            key_suffix: m.key_suffix.unwrap_or_default(),
                            enabled: m.enabled,
                            my_relation,
                            owner_user_id: m.owner_user_id.to_string(),
                            visibility: i32::from(m.visibility),
                        })
                    }
                    Ok(false) => {}
                    Err(e) => return error_response(e, &new_trace_id()),
                }
            }
            ok_json(items)
        }
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn create_provider(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<ProviderBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_MANAGE) {
        return resp;
    }
    // create 必填项校验（Body 字段为兼容 PATCH 部分更新语义而带 default）
    if body.name.is_empty() {
        return error_response(util::AppError::Invalid("name 必填".into()), &new_trace_id());
    }
    if !matches!(body.protocol, 1 | 2) {
        return error_response(
            util::AppError::Invalid("protocol 必须为 1(openai-compatible)/2(anthropic)".into()),
            &new_trace_id(),
        );
    }
    let id = Uuid::now_v7();
    let (enc, suffix) = match body.api_key.as_deref() {
        Some(k) if !k.is_empty() => match seal_key(&state, &ctx.tenant_id, id, k) {
            Ok(v) => v,
            Err(e) => return error_response(e, &new_trace_id()),
        },
        _ => (None, None),
    };
    let am = db_entities::llm_providers::ActiveModel {
        id: Set(id),
        tenant_id: Set(ctx.tenant_id),
        name: Set(body.name),
        protocol: Set(body.protocol),
        base_url: Set(body.base_url.unwrap_or_default()),
        api_key_enc: Set(enc),
        key_suffix: Set(suffix),
        enabled: Set(body.enabled.unwrap_or(true)),
        team_id: Set(ctx.team_id),
        // 新建的供应商对全团队可见，属主是创建人
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        owner_user_id: Set(ctx.principal.user_id),
    };
    match am.insert(state.db.conn()).await {
        Ok(m) => ok_json(ProviderDto {
            id: m.id.to_string(),
            team_id: m.team_id.to_string(),
            name: m.name,
            protocol: i32::from(m.protocol),
            base_url: m.base_url,
            key_suffix: m.key_suffix.unwrap_or_default(),
            enabled: m.enabled,
            my_relation: "owner".into(),
            owner_user_id: m.owner_user_id.to_string(),
            visibility: i32::from(m.visibility),
        }),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 明文 key 信封加密入库，返回 (密文, 末 5 位回显串)。AAD 绑定
/// `llm_providers:{tenant}:{id}`——跨行密文搬运即解密失败（防行身份混淆）。
fn seal_key(
    state: &AppState,
    tenant: &Uuid,
    id: Uuid,
    key: &str,
) -> util::AppResult<(Option<Vec<u8>>, Option<String>)> {
    let mk = state.key.master_key()?;
    let aad = format!("llm_providers:{tenant}:{id}");
    let sealed = util::crypto::envelope::seal(&mk, key.as_bytes(), aad.as_bytes())?;
    let suffix = key
        .chars()
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    Ok((Some(sealed), Some(suffix)))
}

pub async fn patch_provider(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<ProviderBody>,
) -> Response {
    // §4.1 修改 = `provider:manage` ∨ 属主 ∨ editor 授权（矩阵门取代纯码门）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::Provider,
        ResourceAction::Update,
        id,
    )
    .await
    {
        return error_response(e, &new_trace_id());
    }
    let m = match db_entities::llm_providers::Entity::find_by_id(id)
        .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let mut am = m.into_active_model();
    if !body.name.is_empty() {
        am.name = Set(body.name);
    }
    if let Some(b) = body.base_url {
        am.base_url = Set(b);
    }
    if let Some(k) = body.api_key.as_deref()
        && !k.is_empty()
    {
        match seal_key(&state, &ctx.tenant_id, id, k) {
            Ok((enc, suffix)) => {
                am.api_key_enc = Set(enc);
                am.key_suffix = Set(suffix);
            }
            Err(e) => return error_response(e, &new_trace_id()),
        }
    }
    if let Some(e) = body.enabled {
        am.enabled = Set(e);
    }
    match am.update(state.db.conn()).await {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

pub async fn delete_provider(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    // §4.1 删除 = `provider:manage` ∨ 属主（editor 授权不含删除）
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::Provider,
        ResourceAction::Delete,
        id,
    )
    .await
    {
        return error_response(e, &new_trace_id());
    }
    // QA-DEF-P2-09（owner 定案：绑定会话不应逐个手清）：删除**始终允许**——模型随
    // DB 级 CASCADE（fk_llm_models_provider）自动清；被绑定会话原样保留
    // （sessions.provider_id 悬空为设计内状态），运行期解析链显式报错「供应商不存
    // 在或已删除——请重选」（批4a 显式失败哲学：不静默重绑）。影响面透明化走
    // bound-sessions 清单端点（弹窗展开明细），不在删除路径拦截。
    match db_entities::llm_providers::Entity::delete_by_id(id)
        .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// GET /teams/{team}/providers/{id}/bound-sessions（QA-DEF-P2-09）：供应商的绑定
/// 会话清单——删除确认弹窗「影响面展开」数据源。可见性三重过滤与 sessions list
/// 同源（manage_any 全团队 ∨ 本人 ∨ session grants）；provider 需可读（防探测：
/// 异团队/不存在 → 404）。子代理子会话不出用户清单（同 sessions list 语义）。
pub async fn list_provider_bound_sessions(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(e) = can_use_resource(
        &state,
        &ctx,
        ResourceType::Provider,
        ResourceAction::Read,
        id,
    )
    .await
    {
        return error_response(e, &new_trace_id());
    }
    let manage_any = ctx.perms.contains(auth::authz::perms::SESSION_MANAGE_ANY);
    let (owner, grant_ids) = if manage_any {
        (None, Vec::new())
    } else {
        let grant_ids = match db_entities::grants::Entity::find()
            .filter(db_entities::grants::Column::TenantId.eq(ctx.tenant_id))
            .filter(db_entities::grants::Column::SubjectId.eq(ctx.principal.user_id))
            .filter(db_entities::grants::Column::ResourceType.eq("session"))
            .all(state.db.conn())
            .await
        {
            Ok(rows) => rows.into_iter().map(|g| g.resource_id).collect(),
            Err(e) => return error_response(db_err(e), &new_trace_id()),
        };
        (Some(ctx.principal.user_id), grant_ids)
    };
    let mut q = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TeamId.eq(ctx.team_id))
        .filter(db_entities::sessions::Column::ProviderId.eq(id))
        // 方言分支收口 db-core::dialect（返工对照 WSL 发现 #5）
        .filter(db_core::dialect::ctx_origin_not_subagent(
            sea_orm::ConnectionTrait::get_database_backend(state.db.conn()),
        ))
        .order_by_desc(db_entities::sessions::Column::LastActiveAt);
    if owner.is_some() || !grant_ids.is_empty() {
        let mut cond = sea_orm::Condition::any();
        if let Some(owner) = owner {
            cond = cond.add(db_entities::sessions::Column::OwnerUserId.eq(owner));
        }
        if !grant_ids.is_empty() {
            cond = cond.add(db_entities::sessions::Column::Id.is_in(grant_ids));
        }
        q = q.filter(cond);
    }
    match q.all(state.db.conn()).await {
        Ok(rows) => {
            // 模型感知 thinking 回显（item 110 低项 1：effective 值与实际下发同源）
            let dtos = session::to_dtos_with_models(&state.db, rows).await;
            ok_json(serde_json::to_value(dtos).unwrap_or_default())
        }
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// probe：egress 守卫（私网/DNS rebinding 拦截，host 提取剥路径）→ 本地
/// probe_provider_models 拉模型列表（client 禁重定向，302 跳私网不绕守卫）。
/// 探测端点不向上抛错：不可达/被守卫拦截/上游失败一律折叠为
/// `ProbeResult{ok:false}` 200 信封（与 mcp probe 同语义；brief 原形态对守卫拦截
/// 返回 Forbidden，与本任务测试断言的允许集冲突，对齐测试契约并登记偏差）。
pub async fn probe_provider(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_MANAGE) {
        return resp;
    }
    let m = match db_entities::llm_providers::Entity::find_by_id(id)
        .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let base_url = m.base_url.clone();
    if base_url.is_empty() {
        return error_response(
            util::AppError::Invalid("provider 未配置 baseUrl".into()),
            &new_trace_id(),
        );
    }
    // 审查 I2：先剥 path/query/fragment 再取 host——"https://api.openai.com/v1" 的
    // host 是 "api.openai.com" 而非 "api.openai.com/v1"（后者解析失败被守卫误拦）
    let host = crate::egress::url_host(&base_url);
    if !crate::egress::is_public_egress(host) {
        return ok_json(ProbeResult {
            ok: false,
            message: "目标不在公网可达范围（egress 守卫拦截）".into(),
            models: vec![],
        });
    }
    // 审查 M2：已入库密文解密失败时不得匿名探测（无凭证外联语义错误）——跳过该
    // provider 折叠为探测失败；未配置密文则保持匿名探测（部分 provider 无需鉴权）
    let api_key = match m.api_key_enc.as_deref() {
        None => String::new(),
        Some(enc) => match open_key(&state, &ctx.tenant_id, m.id, enc) {
            Some(k) => k,
            None => {
                tracing::warn!(provider = %m.id, "provider 凭证解密失败，跳过探测");
                return ok_json(ProbeResult {
                    ok: false,
                    message: "api key 解密失败，无法探测".into(),
                    models: vec![],
                });
            }
        },
    };
    let protocol = llm::ProviderProtocol::from_i16(m.protocol)
        .ok()
        .unwrap_or(llm::ProviderProtocol::OpenAiCompatible);
    match probe_provider_models(protocol, &base_url, &api_key).await {
        Ok(models) => ok_json(ProbeResult {
            ok: true,
            message: "ok".into(),
            models,
        }),
        Err(e) => ok_json(ProbeResult {
            ok: false,
            message: util::ErrorEnvelope::from(e).message,
            models: vec![],
        }),
    }
}

/// provider 探测（本地实现，契约 E 不含此原语）：GET {base_url}/models
/// （openai-compatible）或 {base_url}/v1/models（anthropic），Bearer 鉴权，取
/// data[].id。仅管理面探测调用；超时 10s；错误细节经 ErrorEnvelope.message 回显
/// （不含密钥）。base_url 尾部 '/' 归一（审查 M3：防 base_url="…/v1/" 拼出
/// /v1/models/models 畸形路径）。
///
/// SSRF 防线（审查 I3）：redirect Policy::none()——默认 Client 跟随 10 次重定向，
/// 公网探测端点 302 跳内网即绕过 egress 守卫（守卫只校验首跳）。V1 的 DNS
/// rebinding 依赖 egress::is_public_egress 字面校验，连接期复检归后续版本。
async fn probe_provider_models(
    protocol: llm::ProviderProtocol,
    base_url: &str,
    api_key: &str,
) -> util::AppResult<Vec<String>> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| util::AppError::Internal(format!("http client 构造失败：{e}")))?;
    let base = base_url.trim_end_matches('/');
    let url = match protocol {
        llm::ProviderProtocol::OpenAiCompatible => format!("{base}/models"),
        llm::ProviderProtocol::Anthropic => format!("{base}/v1/models"),
    };
    let resp = client
        .get(&url)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|e| util::AppError::Upstream(format!("provider 不可达：{e}")))?;
    if !resp.status().is_success() {
        return Err(util::AppError::Upstream(format!(
            "provider 返回 {}",
            resp.status()
        )));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| util::AppError::Upstream(format!("模型列表解析失败：{e}")))?;
    parse_models_payload(&v)
}

/// 模型列表载荷解析（QA-DEF-P2-04：探针假绿根治）。智谱系网关把鉴权失败包进
/// HTTP 200 信封（实测 `{"code":401,"msg":"令牌已过期或验证不正确","success":false}`
/// ——dummy key 双端点双头复现实锤）——只看 HTTP status 会 ok:true 假绿，与出话
/// 路径 401 分歧。判据：无 `data` 数组即按业务错误折叠（官方 Anthropic/OpenAI
/// 形态恒有 data；信封形态透出 msg），有 data 才提取模型 id 列表。
fn parse_models_payload(v: &serde_json::Value) -> util::AppResult<Vec<String>> {
    let Some(arr) = v["data"].as_array() else {
        let msg = v["msg"]
            .as_str()
            .or_else(|| v["error"]["message"].as_str())
            .unwrap_or("响应缺 models data（业务错误信封）");
        return Err(util::AppError::Upstream(format!(
            "provider 返回业务错误：{msg}"
        )));
    };
    Ok(arr
        .iter()
        .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
        .collect())
}

#[cfg(test)]
mod probe_payload_tests {
    use super::parse_models_payload;

    /// 智谱 200 信封鉴权失败（owner 实测假绿形态）→ 必须折叠为 Upstream 错误
    #[test]
    fn zhipu_envelope_auth_failure_is_not_ok() {
        let v = serde_json::json!({
            "code": 401, "msg": "令牌已过期或验证不正确", "success": false
        });
        let err = match parse_models_payload(&v) {
            Err(e) => e,
            Ok(ids) => panic!("应为业务错误信封，实得 {ids:?}"),
        };
        assert!(
            matches!(err, util::AppError::Upstream(ref m) if m.contains("令牌已过期或验证不正确")),
            "{err}"
        );
    }

    /// 官方形态（Anthropic/OpenAI data 数组）→ 正常提取
    #[test]
    fn official_data_array_extracts_ids() {
        let v = serde_json::json!({ "data": [{"id": "glm-5.3-flash"}, {"id": "m2"}] });
        let ids = match parse_models_payload(&v) {
            Ok(ids) => ids,
            Err(e) => panic!("官方形态应正常提取，实得 {e}"),
        };
        assert_eq!(ids, vec!["glm-5.3-flash".to_string(), "m2".to_string()]);
    }

    /// 有效 key + 零模型（data 空数组）→ ok 且空列表
    #[test]
    fn empty_data_is_ok_empty() {
        let v = serde_json::json!({ "data": [] });
        assert!(
            matches!(parse_models_payload(&v), Ok(ref ids) if ids.is_empty()),
            "data 空数组应为 ok 空列表"
        );
    }
}

/// 信封解密出明文 key（probe 请求鉴权用）；密钥缺失/解密失败回 None（调用方
/// 按审查 M2 区分：解密失败跳过探测并 warn，而非匿名外联）。
fn open_key(state: &AppState, tenant: &Uuid, id: Uuid, sealed: &[u8]) -> Option<String> {
    let mk = state.key.master_key().ok()?;
    let aad = format!("llm_providers:{tenant}:{id}");
    let plain = util::crypto::envelope::open(&mk, sealed, aad.as_bytes()).ok()?;
    String::from_utf8(plain).ok()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelBody {
    /// create 必填；PATCH 语义为部分更新，缺省字段不改动（空串即忽略）
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model_key: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
    /// 能力四元组（流程测试实测修正：原实现 body 无此字段、create 恒 Set(None)
    /// ——窗口/预算全零导致 compaction 空转）。落库走 snake 规范形（llm db_source
    /// binding 读 "context_window" 键），GET 侧 parse_caps 双键容忍
    #[serde(default)]
    pub capabilities: Option<wire::dto::ModelCapabilities>,
}

/// 能力四元组 → 规范 JSON（snake 键：与 llm/src/db_source.rs binding 的读键一致；
/// 前端面由 parse_caps 转换，存储面单一形态防两读漂移）
/// 用途标签受控词表（批4a；词表外 1001 拒绝——QA 评审点：受控词表校验格）。
pub const MODEL_TAGS_ALLOWED: &[&str] = &["complex", "vision", "compaction", "simple"];

/// tags 受控词表校验（批4a；空 tags 合法，词表外 1001 拒绝——QA 评审点校验格）。
fn validate_model_tags(caps: &Option<wire::dto::ModelCapabilities>) -> Result<(), util::AppError> {
    if let Some(c) = caps {
        for t in &c.tags {
            if !MODEL_TAGS_ALLOWED.contains(&t.as_str()) {
                return Err(util::AppError::Invalid(format!(
                    "模型用途标签 \"{t}\" 不在受控词表（允许：{}）",
                    MODEL_TAGS_ALLOWED.join("/")
                )));
            }
        }
    }
    Ok(())
}

fn caps_to_json(c: wire::dto::ModelCapabilities) -> serde_json::Value {
    serde_json::json!({
        "context_window": c.context_window,
        "thinking": c.thinking,
        "vision": c.vision,
        "max_output": c.max_output,
        "tags": c.tags,
    })
}

pub async fn list_models(State(state): State<AppState>, ctx: TeamCtx) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_READ) {
        return resp;
    }
    match db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::TenantId.eq(ctx.tenant_id))
        .all(state.db.conn())
        .await
    {
        Ok(rows) => ok_json(
            rows.into_iter()
                .map(|m| ModelDto {
                    id: m.id.to_string(),
                    provider_id: m.provider_id.to_string(),
                    model_key: m.model_key,
                    display_name: m.display_name,
                    capabilities: parse_caps(m.capabilities),
                    is_default: m.default_chat_model_id.map(|d| d == m.id).unwrap_or(false),
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// capabilities 列（snake 规范 JSON，llm binding 读键同形）→ wire ModelCapabilities；
/// 缺省/形态漂移（含历史 camelCase 行）双键容忍回退零值默认（能力字段 UI 展示
/// 语义 + 推理窗口语义，不阻断列表）。
fn parse_caps(v: Option<serde_json::Value>) -> wire::dto::ModelCapabilities {
    let read_u64 = |j: &serde_json::Value, snake: &str, camel: &str| -> u64 {
        j.get(snake)
            .or_else(|| j.get(camel))
            .and_then(|x| x.as_u64())
            .unwrap_or(0)
    };
    let read_bool = |j: &serde_json::Value, key: &str| -> bool {
        j.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
    };
    let read_tags = |j: &serde_json::Value| -> Vec<String> {
        j.get("tags")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    match v {
        Some(j) => wire::dto::ModelCapabilities {
            context_window: read_u64(&j, "context_window", "contextWindow"),
            thinking: read_bool(&j, "thinking"),
            vision: read_bool(&j, "vision"),
            max_output: read_u64(&j, "max_output", "maxOutput"),
            tags: read_tags(&j),
        },
        None => wire::dto::ModelCapabilities {
            context_window: 0,
            thinking: false,
            vision: false,
            max_output: 0,
            tags: Vec::new(),
        },
    }
}

pub async fn create_model(
    State(state): State<AppState>,
    ctx: TeamCtx,
    axum::Json(body): axum::Json<ModelBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_MANAGE) {
        return resp;
    }
    // create 必填项校验（Body 字段为兼容 PATCH 部分更新语义而带 default）
    if let Err(e) = validate_model_tags(&body.capabilities) {
        return error_response(e, &new_trace_id());
    }
    if body.model_key.is_empty() {
        return error_response(
            util::AppError::Invalid("modelKey 必填".into()),
            &new_trace_id(),
        );
    }
    let Ok(provider_id) = Uuid::parse_str(&body.provider_id) else {
        return error_response(
            util::AppError::Invalid("providerId 非法".into()),
            &new_trace_id(),
        );
    };
    // 审查 I5：provider 行必须存在且同租户——放任跨租户关联会以 FK/租户语义错误
    // 落 503/脏数据，应在参数校验层拒绝（400）
    match db_entities::llm_providers::Entity::find_by_id(provider_id)
        .filter(db_entities::llm_providers::Column::TeamId.eq(ctx.team_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => {
            return error_response(
                util::AppError::Invalid("providerId 不存在或不属于当前租户".into()),
                &new_trace_id(),
            );
        }
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    }
    let id = Uuid::now_v7();
    let am = db_entities::llm_models::ActiveModel {
        id: Set(id),
        tenant_id: Set(ctx.tenant_id),
        provider_id: Set(provider_id),
        model_key: Set(body.model_key.clone()),
        display_name: Set(body.display_name.unwrap_or(body.model_key)),
        capabilities: Set(body.capabilities.map(caps_to_json)),
        default_chat_model_id: Set(if body.is_default.unwrap_or(false) {
            Some(id)
        } else {
            None
        }),
    };
    // 审查 I4：置默认走事务——先清同租户其它行的 default_chat_model_id 再插入
    // （UNIQUE(tenant_id, default_chat_model_id) 下双默认会落 DB 唯一冲突 503）
    let txn = match state.db.conn().begin().await {
        Ok(t) => t,
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    if body.is_default.unwrap_or(false)
        && let Err(e) = clear_other_defaults(&ctx.tenant_id, id, &txn).await
    {
        return error_response(e, &new_trace_id());
    }
    match am.insert(&txn).await {
        Ok(_) => match txn.commit().await {
            Ok(_) => ok_json(serde_json::json!({ "id": id.to_string() })),
            Err(e) => error_response(db_err(e), &new_trace_id()),
        },
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}

/// 审查 I4：唯一默认语义——在事务内清除同租户其它行的 default_chat_model_id
/// （keep_id 行保留/写入默认）。"最后设置者胜"，杜绝同租户双默认。
async fn clear_other_defaults(
    tenant: &Uuid,
    keep_id: Uuid,
    txn: &sea_orm::DatabaseTransaction,
) -> util::AppResult<()> {
    use sea_orm::sea_query::Expr;
    db_entities::llm_models::Entity::update_many()
        .col_expr(
            db_entities::llm_models::Column::DefaultChatModelId,
            Expr::value(None::<Uuid>),
        )
        .filter(db_entities::llm_models::Column::TenantId.eq(*tenant))
        .filter(db_entities::llm_models::Column::DefaultChatModelId.is_not_null())
        .filter(db_entities::llm_models::Column::Id.ne(keep_id))
        .exec(txn)
        .await
        .map(|_| ())
        .map_err(db_err)
}

pub async fn patch_model(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
    axum::Json(body): axum::Json<ModelBody>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_MANAGE) {
        return resp;
    }
    if let Err(e) = validate_model_tags(&body.capabilities) {
        return error_response(e, &new_trace_id());
    }
    let m = match db_entities::llm_models::Entity::find_by_id(id)
        .filter(db_entities::llm_models::Column::TenantId.eq(ctx.tenant_id))
        .one(state.db.conn())
        .await
    {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(util::AppError::NotFound, &new_trace_id()),
        Err(e) => return error_response(db_err(e), &new_trace_id()),
    };
    let mut am = m.into_active_model();
    if let Some(d) = body.display_name {
        // 审查 M4：display_name 空串拒绝（PATCH 部分更新里空串即清空显示名，无语义）
        if d.is_empty() {
            return error_response(
                util::AppError::Invalid("displayName 不能为空".into()),
                &new_trace_id(),
            );
        }
        am.display_name = Set(d);
    }
    if let Some(def) = body.is_default {
        // 自引用：= 本行 id 或 NULL（§2.2）
        am.default_chat_model_id = Set(if def { Some(id) } else { None });
    }
    if let Some(caps) = body.capabilities {
        // 能力补丁（流程测试修正配套）：snake 规范形落库（llm binding 读键同形）
        am.capabilities = Set(Some(caps_to_json(caps)));
    }
    if body.is_default.unwrap_or(false) {
        // 审查 I4：唯一默认——事务内先清同租户其它行的 default_chat_model_id 再更新
        let txn = match state.db.conn().begin().await {
            Ok(t) => t,
            Err(e) => return error_response(db_err(e), &new_trace_id()),
        };
        if let Err(e) = clear_other_defaults(&ctx.tenant_id, id, &txn).await {
            return error_response(e, &new_trace_id());
        }
        match am.update(&txn).await {
            Ok(_) => match txn.commit().await {
                Ok(_) => ok_json(serde_json::json!({})),
                Err(e) => error_response(db_err(e), &new_trace_id()),
            },
            Err(e) => error_response(db_err(e), &new_trace_id()),
        }
    } else {
        match am.update(state.db.conn()).await {
            Ok(_) => ok_json(serde_json::json!({})),
            Err(e) => error_response(db_err(e), &new_trace_id()),
        }
    }
}

pub async fn delete_model(
    State(state): State<AppState>,
    ctx: TeamCtx,
    Path((_team_id, id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::PROVIDER_MANAGE) {
        return resp;
    }
    match db_entities::llm_models::Entity::delete_by_id(id)
        .filter(db_entities::llm_models::Column::TenantId.eq(ctx.tenant_id))
        .exec(state.db.conn())
        .await
    {
        Ok(_) => ok_json(serde_json::json!({})),
        Err(e) => error_response(db_err(e), &new_trace_id()),
    }
}
