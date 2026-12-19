//! DbModelSource 供应商绑定档解析测试（批4a 必选语义 + 一致性守卫，QA R-b/R-c 定稿口径）：
//! - settings.providerId + modelId 一致 → 用 modelId；
//! - settings.providerId + 悬挂 modelId（模型属其它供应商/不存在）→ **供应商默认模型**
//!   （model_key 字典序首行）；
//! - 供应商停用（enabled=false）→ 降级列 model_id（可用性优先）；
//! - 绑定供应商零模型行 → None（resolver 兜 global_default）；
//! - 无 providerId → 现状列 model_id（零迁移兼容）。
use std::sync::Arc;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

use llm::{DbModelSource, ModelSource};
use util_crypto::KeyProvider;

struct FixedKey;

impl KeyProvider for FixedKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

async fn migrated_db() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("sqlite 夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    db
}

/// 夹具：租户 + 用户 + 两供应商（p1 启用 / p2 停用）+ 三模型（p1 下 a-first/b-second，
/// p2 下 c-only）+ 一个测试会话骨架（settings 由用例自定）。返回 (db, source, tenant, team)。
async fn fixture() -> (
    db_core::Database,
    DbModelSource,
    Uuid,
    Uuid,
    (Uuid, Uuid, Uuid, Uuid),
) {
    let db = migrated_db().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let team = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        name: Set("bind-test".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),

        archived_at: Set(None),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some("bind-owner".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("bind".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 users 失败: {e}"));
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("bind-team".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 teams 失败: {e}"));
    let mk_provider =
        |id: Uuid, name: &str, enabled: bool| db_entities::llm_providers::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant),
            team_id: Set(team),
            name: Set(name.into()),
            protocol: Set(1),
            base_url: Set("https://example.invalid/v1".into()),
            api_key_enc: Set(None),
            key_suffix: Set(None),
            enabled: Set(enabled),
            owner_user_id: Set(owner),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
        };
    let p1 = Uuid::now_v7();
    let p2 = Uuid::now_v7();
    mk_provider(p1, "启用供应商", true)
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 p1 失败: {e}"));
    mk_provider(p2, "停用供应商", false)
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 p2 失败: {e}"));
    let mk_model = |provider: Uuid, key: &str| db_entities::llm_models::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        provider_id: Set(provider),
        model_key: Set(key.into()),
        display_name: Set(key.into()),
        capabilities: Set(None),
        default_chat_model_id: Set(None),
    };
    let m_a_id = mk_model(p1, "a-first")
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 a-first 失败: {e}"))
        .id;
    let m_b_id = mk_model(p1, "b-second")
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 b-second 失败: {e}"))
        .id;
    mk_model(p2, "c-only")
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("插 c-only 失败: {e}"));
    let source = DbModelSource::new(db.clone(), Arc::new(FixedKey));
    (
        db,
        source,
        tenant,
        team,
        // 锚元组：(启用供应商 id, 字典序首模型 id, 第二模型 id, 停用供应商 id)
        (p1, m_a_id, m_b_id, p2),
    )
}

/// 会话行骨架（settings JSON 由用例组装；列 model_id 由用例可选设置）。
async fn seed_session(
    db: &db_core::Database,
    tenant: Uuid,
    owner: Uuid,
    team: Uuid,
    provider: Uuid,
    settings: serde_json::Value,
    column_model: Option<Uuid>,
) -> Uuid {
    // 默认项目行（sessions.project_id 必选语义 FK 父行；查或建）
    let project = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team))
        .filter(db_entities::projects::Column::Name.eq("默认项目"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查默认项目失败: {e}"))
        .map(|p| p.id);
    let project = match project {
        Some(id) => id,
        None => {
            let pid = Uuid::now_v7();
            db_entities::projects::ActiveModel {
                id: Set(pid),
                tenant_id: Set(tenant),
                team_id: Set(team),
                name: Set("默认项目".into()),
                description: Set(None),
                created_by: Set(owner),
                archived_at: Set(None),
                created_at: Set(chrono::Utc::now()),
                updated_at: Set(chrono::Utc::now()),
            }
            .insert(db.conn())
            .await
            .unwrap_or_else(|e| panic!("插默认项目失败: {e}"));
            pid
        }
    };
    let sid = Uuid::now_v7();
    db_entities::sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("bind".into())),
        model_id: Set(column_model),
        settings: Set(Some(settings)),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 sessions 失败: {e}"));
    sid
}

fn caps_json(
    provider_id: &Uuid,
    model_id: Option<&Uuid>,
    task_type: Option<&str>,
) -> serde_json::Value {
    let mut v = serde_json::json!({ "providerId": provider_id.to_string() });
    if let Some(m) = model_id {
        v["modelId"] = serde_json::json!(m.to_string());
    }
    if let Some(tt) = task_type {
        v["taskType"] = serde_json::json!(tt);
    }
    v
}

#[tokio::test]
async fn consistent_provider_and_model_uses_model() {
    let (db, source, tenant, _team, (p1, _m_a, m_b, _p2)) = fixture().await;
    let sid = seed_session(
        &db,
        tenant,
        owner_of(&db, tenant).await,
        team_of(&db, tenant).await,
        p1,
        caps_json(&p1, Some(&m_b), None),
        None,
    )
    .await;
    // providerId=p1 + modelId=b-second（b 属 p1——一致）→ 解析 b
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("解析失败: {e}"));
    assert_eq!(got, Some(m_b), "一致绑定用 modelId");
}

#[tokio::test]
async fn dangling_model_falls_to_provider_first_model() {
    let (db, source, tenant, _team, (p1, m_a, m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    let team = team_of(&db, tenant).await;
    // modelId 指向**不存在**的模型（悬挂）→ 供应商默认（model_key 字典序首 = a-first）
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        caps_json(&p1, Some(&Uuid::now_v7()), None),
        Some(m_b),
    )
    .await;
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got, Some(m_a), "悬挂 modelId 斩断 → 供应商首模型（字典序）");
}

#[tokio::test]
async fn cross_provider_dangling_model_also_guarded() {
    let (db, source, tenant, _team, (p1, m_a, m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    let team = team_of(&db, tenant).await;
    // c-only 属停用 p2——对 p1 绑定而言是跨供应商悬挂模型
    let c_only = db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::ModelKey.eq("c-only"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 c-only 失败: {e}"))
        .unwrap_or_else(|| panic!("c-only 应存在"))
        .id;
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        caps_json(&p1, Some(&c_only), None),
        Some(m_b),
    )
    .await;
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        got,
        Some(m_a),
        "跨供应商悬挂 modelId → 守卫斩断 → p1 首模型（字典序）"
    );
}

#[tokio::test]
async fn no_provider_id_keeps_legacy_column_semantics() {
    let (db, source, tenant, _team, (p1, _m_a, m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    let team = team_of(&db, tenant).await;
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        serde_json::json!({}),
        Some(m_b),
    )
    .await;
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got, Some(m_b), "无 providerId → 现状列语义（零迁移兼容）");
}

#[tokio::test]
async fn bound_provider_with_zero_models_errors_explicitly() {
    let (db, source, tenant, team, (p1, _m_a, m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    // 绑定一个**零模型**的新供应商 → session_model None（resolver 兜 global_default）
    let empty_provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(empty_provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("零模型供应商".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插空模型供应商失败: {e}"));
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        caps_json(&empty_provider, None, None),
        Some(m_b),
    )
    .await;
    // 终裁 fallback=A：零模型行 → 1001 显式报错（不静默降级列 model_id）
    let msg = source
        .session_model(tenant, sid)
        .await
        .err()
        .map(|e| format!("{e}"))
        .unwrap_or_else(|| panic!("绑定零模型供应商必须显式报错（不静默降级）"));
    assert!(msg.contains("无可用模型"), "错误文案含引导：{msg}");
}

/// QA-DEF-P2-13① 补全：spawn 形态 settings（PROVIDER_STATE_KEY 收进
/// `adk:state` 命名空间、无顶层 providerId——session-store create 口径）→
/// 解析链仍命中绑定供应商的默认锚（W-OWNER-02c：漏读曾静默落租户默认模型
/// 命中空上游 本地CC代理 503）。
#[tokio::test]
async fn subagent_adk_state_binding_is_honored() {
    let (db, source, tenant, team, (p1, m_a, _m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    let settings = serde_json::json!({
        "adk:state": { "adk:provider_id": p1.to_string() },
        "ctx_origin": "subagent",
    });
    let sid = seed_session(&db, tenant, owner, team, p1, settings, None).await;
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("adk:state 形态解析失败: {e}"));
    assert_eq!(got, Some(m_a), "adk:state 形态绑定命中 p1 供应商首模型");
}

/// QA-DEF-P2-13①（owner 裁定终版）：子代理执行时**实时读父会话现绑定**——
/// 子会话 settings 携带 parent_session_id 指针 + 旧快照（adk:state 形态，值已
/// 过期），解析命中父行**现** providerId 而非快照（老条目/复用重跑场景：父
/// 绑定后来改过，执行仍归父现绑定）。
#[tokio::test]
async fn subagent_live_parent_binding_over_stale_snapshot() {
    let (db, source, tenant, team, (p1, m_a, _m_b, p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    // 父会话行：现绑定 = p1（disabled 无模型）；子会话快照 adk:state = p2（过期值）
    // 父会话行（经 seed_session 走默认项目 get-or-create 同款路径），现绑定 = p1
    let parent_row = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        serde_json::json!({ "providerId": p1.to_string(), "taskType": "general" }),
        None,
    )
    .await;
    // 子会话：parent_session_id 指针 + 过期快照 p2（列 provider=p2 同为过期形态）
    let settings = serde_json::json!({
        "parent_session_id": parent_row.to_string(),
        "adk:state": { "adk:provider_id": p2.to_string() },
        "ctx_origin": "subagent",
    });
    let sid = seed_session(&db, tenant, owner, team, p2, settings, None).await;
    // 实时父绑定语义：命中父**现**绑定 p1 的首模型 a-first（快照 p2 被忽略）
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("live 绑定解析失败: {e}"));
    assert_eq!(got, Some(m_a), "执行时应命中父现绑定（快照 p2 过期被忽略）");
}

/// QA-DEF-P2-09：删除供应商后遗留绑定的会话（providerId 悬空，设计内状态）→
/// 运行期显式报错**点名「已删除」与「重选」**——不静默漂移（批4a 哲学）。
#[tokio::test]
async fn deleted_provider_session_errors_with_reselect_hint() {
    let (db, source, tenant, _team, (_p1, _m_a, _m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    let team = team_of(&db, tenant).await;
    // settings.providerId 指向**已删除**的供应商（行不在库——供应商删除后的遗留绑定）
    let ghost = Uuid::now_v7();
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        ghost,
        caps_json(&ghost, None, None),
        None,
    )
    .await;
    let err = source
        .session_model(tenant, sid)
        .await
        .err()
        .unwrap_or_else(|| panic!("悬空供应商绑定必须显式报错（不静默降级列 model_id）"));
    // W-NEW-07 收口：变体归 4301 ModelUnavailable（不再走 1001 参数段）——
    // 映射层据此产出「模型不可用：{点名文案}」直达用户面
    let msg = match &err {
        util::AppError::ModelUnavailable(m) => m.clone(),
        other => panic!("悬空面必须 ModelUnavailable，实际 {other:?}"),
    };
    assert!(
        msg.contains("已删除") && msg.contains("重选"),
        "错误点名「已删除」与「请重选」：{msg}"
    );
}

async fn owner_of(db: &db_core::Database, _tenant: Uuid) -> Uuid {
    db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("bind-owner"))
        .one(db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具属主应存在"))
        .id
}

async fn team_of(db: &db_core::Database, tenant: Uuid) -> Uuid {
    db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant))
        .one(db.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("夹具团队应存在"))
        .id
}

#[tokio::test]
async fn task_type_routes_to_tagged_model_and_rejects_without_match() {
    let (db, source, tenant, team, (p1, m_a, _m_b, _p2)) = fixture().await;
    let owner = owner_of(&db, tenant).await;
    // 给 a-first 加 vision 标签（capabilities JSON）
    let vision_model = db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::ModelKey.eq("a-first"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 a-first 失败: {e}"))
        .unwrap_or_else(|| panic!("a-first 应存在"));
    let mut am = db_entities::llm_models::ActiveModel::from(vision_model.clone());
    am.capabilities = Set(Some(serde_json::json!({
        "context_window": 128000, "thinking": false, "vision": true,
        "max_output": 8192, "tags": ["vision"]
    })));
    am.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("更新 tags 失败: {e}"));
    // taskType=vision + 无显式 modelId → 路由到含 vision 标签的 a-first
    // （解析序：一致性守卫仅约束显式 modelId；taskType 路由作用于未显式选模型的会话）
    let sid = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        caps_json(&p1, None, Some("vision")),
        None,
    )
    .await;
    let got = source
        .session_model(tenant, sid)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got, Some(m_a), "taskType 路由命中 vision 模型");

    // taskType=compaction 但供应商无 compaction 模型 → 1001 显式拒绝（fallback=A）
    let sid2 = seed_session(
        &db,
        tenant,
        owner,
        team,
        p1,
        caps_json(&p1, None, Some("compaction")),
        None,
    )
    .await;
    let msg = source
        .session_model(tenant, sid2)
        .await
        .err()
        .map(|e| format!("{e}"))
        .unwrap_or_else(|| panic!("无匹配 tag 必须显式拒绝（fallback=A）"));
    assert!(msg.contains("compaction"), "错误文案含 taskType：{msg}");
}
