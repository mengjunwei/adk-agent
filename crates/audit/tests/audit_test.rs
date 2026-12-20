//! audit 域集成测试（Task 8 Step 1 + 审查修复轮）：脱敏落库 / 检索过滤 / 会话级
//! TTL 归档 / 租户隔离与拒写负例 / 归档容错（read 失败跳过、fork Restrict 容错、
//! 空事件不覆盖归档、极值 retention_days 饱和）。
//! 夹具沿 artifact_test.rs 惯例：临时文件 SQLite DSN（db-core 读写双池 + WAL，
//! 内存库不可用）、迁移建全表、FK 父行（users）预置。
use audit::{AuditQuery, AuditRecorderImpl};
use chrono::{Duration, Utc};
use http_api::audit::{AuditEntry, AuditRecorder};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

/// 生产形态 trace_id：32 位连续 hex（http-api error_map::new_trace_id 同源口径）。
/// 审查 C-1 夹具——若脱敏顺序回退（先并入后 redact），hexkey 规则会把它掩成首字符***。
const TRACE_ID_HEX32: &str = "5f8a9b3c2d1e4f6a7b8c9d0e1f2a3b4c";

/// 临时文件 SQLite + 全表迁移夹具（artifact_test.rs 同款：UUID 命名防并行互踩）。
async fn setup() -> (AuditRecorderImpl, db_core::Database) {
    let file = std::env::temp_dir().join(format!("adk-audit-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    (AuditRecorderImpl::new(db.clone()), db)
}

/// 归档夹具：带对象存储的 recorder（TTL 归档路径专用，共享 local 存储根目录）。
async fn setup_archive() -> (AuditRecorderImpl, db_core::Database, storage::ObjectStorage) {
    let file = std::env::temp_dir().join(format!("adk-audit-arch-{}.db", Uuid::now_v7().simple()));
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let storage = storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("存储初始化失败: {e}"));
    (
        AuditRecorderImpl::with_storage(db.clone(), storage.clone()),
        db,
        storage,
    )
}

/// 审计条目样例（HEAD 协议字段全集，trace_id 用生产 32 hex 形态断言不被掩码）。
fn entry(op: &str) -> AuditEntry {
    AuditEntry {
        tenant_id: None,
        team_id: None,
        user_id: Some(Uuid::now_v7()),
        operation: op.into(),
        resource_type: "sessions".into(),
        resource_id: Some(Uuid::now_v7()),
        detail: Some(serde_json::json!({"note": "联系 a.b@example.com 确认"})),
        ip: "10.0.0.9".into(),
        trace_id: TRACE_ID_HEX32.into(),
        timestamp: Utc::now(),
    }
}

/// 一条最简用户消息事件（归档夹具用）。
fn user_event(text: &str) -> transcript::NewSessionEvent {
    transcript::NewSessionEvent {
        kind: 1,
        role: Some(1),
        agent_path: String::new(),
        text: Some(text.into()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: None,
        output_tokens: None,
    }
}

/// FK 父行 users（sessions.owner_user_id / users.tenant_id 引用）。
async fn insert_user(db: &db_core::Database, id: Uuid, _tenant: Uuid) {
    db_entities::users::ActiveModel {
        id: Set(id),
        username: Set(Some("u1".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("u1".into()),
        is_platform_admin: Set(false),
        created_at: Set(Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败: {e}"));
}

/// sessions 行夹具（FK：owner_user_id → users，foreign_keys=ON 下需父行在先）。
/// 会话自组织基座迁移起归属团队（team_id NOT NULL FK→teams，teams 又 FK→tenants）——
/// 先补 tenants / teams 父行。返回归属团队 id（E 件归属标注 ② 断言面：审计行
/// teamId ← 会话行 team_id）。恒建**存活**会话行——审计 teamId 归属锚定存活会话
/// 的 team_id（归属值不依赖归档状态；硬删裁定退役 sessions.archived_at 后本夹具
/// 不再携带归档参数，归档态需求走 [`mark_archived`] 显式标注）。
async fn insert_session(db: &db_core::Database, id: Uuid, tenant: Uuid, owner: Uuid) -> Uuid {
    let ts = Utc::now();
    // tenants 行查或建（同用例可能多次造会话共用 tenant）
    let tenant_exists = db_entities::tenants::Entity::find_by_id(tenant)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询 tenants 失败: {e}"));
    if tenant_exists.is_none() {
        db_entities::tenants::ActiveModel {
            id: Set(tenant),
            status: Set(1),
            archived_at: Set(None),
            created_by: Set(None),
            name: Set(format!("audit-{tenant}")),
            brand_ref: Set(None),
            created_at: Set(Utc::now()),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具插入 tenants 失败: {e}"));
    }
    // teams 行查或建（UNIQUE(tenant_id,name)——「默认团队」同租户只建一次）
    let team_row = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant))
        .filter(db_entities::teams::Column::Name.eq("默认团队"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询 teams 失败: {e}"));
    let team = match team_row {
        Some(m) => m.id,
        None => {
            let t = Uuid::now_v7();
            db_entities::teams::ActiveModel {
                id: Set(t),
                tenant_id: Set(tenant),
                name: Set("默认团队".into()),
                created_by: Set(owner),
                created_at: Set(Utc::now()),
                archived_at: Set(None),
            }
            .insert(db.conn())
            .await
            .unwrap_or_else(|e| panic!("夹具插入 teams 失败: {e}"));
            t
        }
    };
    // 默认项目行（必选语义 FK 父行；查或建——同用例多次造会话共用）
    let project_exists = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team))
        .filter(db_entities::projects::Column::Name.eq("默认项目"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询 projects 失败: {e}"));
    let project_id = match project_exists {
        Some(p) => p.id,
        None => {
            let t = Uuid::now_v7();
            db_entities::projects::ActiveModel {
                id: Set(t),
                tenant_id: Set(tenant),
                team_id: Set(team),
                name: Set("默认项目".into()),
                description: Set(None),
                created_by: Set(owner),
                archived_at: Set(None),
                created_at: Set(Utc::now()),
                updated_at: Set(Utc::now()),
            }
            .insert(db.conn())
            .await
            .unwrap_or_else(|e| panic!("夹具插入 projects 失败: {e}"));
            t
        }
    };
    // 默认供应商行（sessions.provider_id 必选语义 FK 父行；查或建）
    let provider_exists = db_entities::llm_providers::Entity::find()
        .filter(db_entities::llm_providers::Column::TeamId.eq(team))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询 providers 失败: {e}"));
    let provider_id = match provider_exists {
        Some(p) => p.id,
        None => {
            let t = Uuid::now_v7();
            db_entities::llm_providers::ActiveModel {
                id: Set(t),
                tenant_id: Set(tenant),
                team_id: Set(team),
                name: Set("audit-provider".into()),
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
            .unwrap_or_else(|e| panic!("夹具插入 providers 失败: {e}"));
            t
        }
    };
    db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project_id),
        provider_id: Set(provider_id),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(ts),
        created_at: Set(ts),
        updated_at: Set(ts),
        // archived_at 不显式置列（NotSet→NULL 缺省）——硬删裁定退役该列后本夹具
        // 零耦合（归属恒锚存活会话行；归档态需求走 mark_archived）
        ..Default::default()
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
    team
}

/// 归档态显式标注（仅归档域（TTL archive_session_events）测试用——分支基线仍存
/// sessions.archived_at 列；硬删裁定退役后随归档域重构一并消解。审计归属测试
/// 不使用本助手：teamId 归属恒锚存活会话行）。
async fn mark_archived(db: &db_core::Database, id: Uuid, at: chrono::DateTime<Utc>) {
    use sea_orm::IntoActiveModel;
    let row = db_entities::sessions::Entity::find_by_id(id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询会话失败: {e}"))
        .unwrap_or_else(|| panic!("夹具会话行缺席: {id}"));
    let mut am = row.into_active_model();
    am.archived_at = Set(Some(at));
    am.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具归档标注失败: {e}"));
}

#[tokio::test]
async fn record_redacts_detail_and_persists() {
    let (rec, _db) = setup().await;
    let tenant = Uuid::now_v7();
    let mut e = entry("sessions.create");
    e.tenant_id = Some(tenant);
    rec.record(e)
        .await
        .ok()
        .unwrap_or_else(|| panic!("写入失败"));
    let rows = rec
        .query(
            tenant,
            AuditQuery {
                user_id: None,
                operation: None,
                before: None,
                limit: 10,
            },
        )
        .await
        .ok()
        .unwrap_or_default();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].operation, "sessions.create");
    assert_eq!(rows[0].ip, "10.0.0.9");
    let detail_json = serde_json::to_string(&rows[0].detail).unwrap_or_default();
    assert!(
        !detail_json.contains("a.b@example.com"),
        "detail 必须经 util_redact 脱敏"
    );
    // util_redact 掩码形态：整串掩码仅保留首字符（域名一并掩掉，非保留域名的 "@" 形态）
    assert!(detail_json.contains("a***"), "保留掩码形态");
    // C-1：trace_id 不进 redact 管道，32 hex 原样落库保证与 ErrorEnvelope 串链
    assert!(
        detail_json.contains(TRACE_ID_HEX32),
        "32 hex trace_id 必须原样落库（hexkey 规则不得掩码）"
    );
}

/// tenant_id 缺失拒写（audit_logs 租户列 NOT NULL，审查负例）。
#[tokio::test]
async fn record_rejects_missing_tenant() {
    let (rec, _db) = setup().await;
    let e = entry("sessions.create"); // tenant_id 保持 None
    let Some(env) = rec.record(e).await.err() else {
        panic!("缺 tenant_id 必须拒写");
    };
    assert_eq!(env.code, util::ErrorCode::INVALID_PARAM, "校验类错误码");
}

/// 跨租户隔离负例：租户 A/B 各写一条，A 检索结果不得含租户 B 的行。
#[tokio::test]
async fn query_isolates_tenants() {
    let (rec, _db) = setup().await;
    let tenant_a = Uuid::now_v7();
    let tenant_b = Uuid::now_v7();
    for (t, op) in [(tenant_a, "a.op"), (tenant_b, "b.op")] {
        let mut e = entry(op);
        e.tenant_id = Some(t);
        rec.record(e)
            .await
            .ok()
            .unwrap_or_else(|| panic!("写入失败: {op}"));
    }
    let q = AuditQuery {
        user_id: None,
        operation: None,
        before: None,
        limit: 10,
    };
    let rows_a = rec
        .query(tenant_a, q.clone())
        .await
        .ok()
        .unwrap_or_default();
    assert_eq!(rows_a.len(), 1, "租户 A 只见自己的行");
    assert_eq!(rows_a[0].operation, "a.op", "不得读到租户 B 的行");
    let rows_b = rec.query(tenant_b, q).await.ok().unwrap_or_default();
    assert_eq!(rows_b.len(), 1);
    assert_eq!(rows_b[0].operation, "b.op");
}

/// E 件归属标注 ②：审计行 teamId 全链透出——写入带 team_id → 检索投影（camelCase）
/// 与 http-api 侧 AuditLogRow（AuditQueryProvider 映射面）都携带；无团队上下文的
/// 行（None 写入）两投影同为 None。
#[tokio::test]
async fn query_returns_team_attribution() {
    let (rec, _db) = setup().await;
    let tenant = Uuid::now_v7();
    let team = Uuid::now_v7();
    let mut e = entry("sessions.create");
    e.tenant_id = Some(tenant);
    e.team_id = Some(team);
    rec.record(e)
        .await
        .ok()
        .unwrap_or_else(|| panic!("写入失败"));
    let mut anon = entry("platform.update");
    anon.tenant_id = Some(tenant);
    rec.record(anon)
        .await
        .ok()
        .unwrap_or_else(|| panic!("写入失败（无团队行）"));
    let q = AuditQuery {
        user_id: None,
        operation: None,
        before: None,
        limit: 10,
    };
    // audit crate 检索投影
    let rows = rec.query(tenant, q).await.ok().unwrap_or_default();
    assert_eq!(rows.len(), 2);
    let with_team = rows
        .iter()
        .find(|r| r.operation == "sessions.create")
        .unwrap_or_else(|| panic!("带团队行缺席"));
    assert_eq!(
        with_team.team_id.as_deref(),
        Some(team.to_string().as_str()),
        "检索投影 teamId = 写入团队"
    );
    let no_team = rows
        .iter()
        .find(|r| r.operation == "platform.update")
        .unwrap_or_else(|| panic!("无团队行缺席"));
    assert_eq!(no_team.team_id, None, "无团队上下文行投影 None");
    // http-api 侧 AuditLogRow（端点直出形态，AuditQueryProvider 映射）——显式
    // trait 调用（固有 query 收 AuditQuery，与 filter 形态同名须消歧）
    let provider_rows = http_api::audit::AuditQueryProvider::query(
        &rec,
        tenant,
        http_api::audit::AuditQueryFilter {
            user_id: None,
            operation: None,
            before: None,
            limit: 10,
        },
    )
    .await
    .ok()
    .unwrap_or_default();
    assert_eq!(provider_rows.len(), 2, "provider 映射行数一致");
    let mapped = provider_rows
        .iter()
        .find(|r| r.operation == "sessions.create")
        .unwrap_or_else(|| panic!("provider 行缺席"));
    assert_eq!(
        mapped.team_id.as_deref(),
        Some(team.to_string().as_str()),
        "AuditLogRow.teamId ← 检索投影透传（端点直出形态）"
    );
}

#[tokio::test]
async fn query_filters_by_operation_and_user() {
    let (rec, _db) = setup().await;
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    for op in ["sessions.create", "sessions.update", "providers.create"] {
        let mut e = entry(op);
        e.tenant_id = Some(tenant);
        e.user_id = Some(user);
        rec.record(e)
            .await
            .ok()
            .unwrap_or_else(|| panic!("写入失败: {op}"));
    }
    let q = AuditQuery {
        user_id: None,
        operation: Some("sessions.update".into()),
        before: None,
        limit: 10,
    };
    assert_eq!(rec.query(tenant, q).await.ok().unwrap_or_default().len(), 1);
    let q2 = AuditQuery {
        user_id: Some(user),
        operation: None,
        before: None,
        limit: 2,
    };
    assert_eq!(
        rec.query(tenant, q2).await.ok().unwrap_or_default().len(),
        2,
        "limit 生效"
    );
}

#[tokio::test]
async fn archive_session_events_moves_expired_sessions() {
    let (rec, db, storage) = setup_archive().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    insert_user(&db, owner, tenant).await;
    let ts = transcript::TranscriptStore::new(db.clone(), storage);
    let sid = Uuid::now_v7();
    // 建一个已归档且归档时间早于保留期的会话 + 事件
    let old = Utc::now() - Duration::days(90);
    insert_session(&db, sid, tenant, owner).await;
    mark_archived(&db, sid, old).await;
    ts.append(sid, &mut vec![user_event("历史消息")])
        .await
        .unwrap_or_else(|e| panic!("夹具追加事件失败: {e}"));
    // 未归档的活跃会话不应被动
    let live = Uuid::now_v7();
    insert_session(&db, live, tenant, owner).await;
    ts.append(live, &mut vec![user_event("live")])
        .await
        .unwrap_or_else(|e| panic!("夹具追加事件失败: {e}"));
    // RFC3339 串（to_string 的 "… UTC" 后缀不可被 FromStr 解析，翻页/归档游标需可往返）
    let now = Utc::now().to_rfc3339();
    let archived_count = rec
        .archive_session_events(now, 30)
        .await
        .unwrap_or_else(|e| panic!("归档失败: {e}"));
    assert_eq!(archived_count, 1, "仅过期已归档会话被归档");
    assert!(
        ts.read(sid, 0, 100).await.unwrap_or_default().is_empty(),
        "事件已清理"
    );
    assert_eq!(
        ts.read(live, 0, 100).await.unwrap_or_default().len(),
        1,
        "活跃会话不受影响"
    );
}

/// I-2：事件 blob 读失败的会话必须整会话跳过（不删行、不产生空归档覆盖），
/// 且不中断整批——同批的正常会话照常归档。
#[tokio::test]
async fn archive_skips_unreadable_blob_and_continues_batch() {
    let (rec, db, storage) = setup_archive().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    insert_user(&db, owner, tenant).await;
    let old = Utc::now() - Duration::days(90);
    // 正常过期会话：应被归档
    let good = Uuid::now_v7();
    insert_session(&db, good, tenant, owner).await;
    mark_archived(&db, good, old).await;
    let ts = transcript::TranscriptStore::new(db.clone(), storage);
    ts.append(good, &mut vec![user_event("good")])
        .await
        .unwrap_or_else(|e| panic!("夹具追加事件失败: {e}"));
    // 损坏过期会话：事件行 content_ref 指向不存在的 blob（hydrate 必失败）
    let bad = Uuid::now_v7();
    insert_session(&db, bad, tenant, owner).await;
    mark_archived(&db, bad, old).await;
    db_entities::session_events::ActiveModel {
        session_id: Set(bad),
        tenant_id: Set(tenant),
        ordinal: Set(1),
        kind: Set(1),
        role: Set(Some(1)),
        agent_path: Set(String::new()),
        text: Set(None),
        content_ref: Set(Some("events/missing/deadbeef.bin".into())),
        content_digest: Set(Some(vec![0u8; 32])),
        meta: Set(None),
        input_tokens: Set(None),
        output_tokens: Set(None),
        created_at: Set(Utc::now()),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入损坏事件行失败: {e}"));
    let archived = rec
        .archive_session_events(Utc::now().to_rfc3339(), 30)
        .await
        .unwrap_or_else(|e| panic!("归档失败: {e}"));
    assert_eq!(archived, 1, "坏会话跳过后好会话仍归档（不中断整批）");
    // 坏会话原状保留：行与事件行均不删
    let bad_rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(bad))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询坏会话事件行失败: {e}"));
    assert_eq!(bad_rows.len(), 1, "read 失败会话的事件行保留");
    let bad_session = db_entities::sessions::Entity::find_by_id(bad)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询坏会话行失败: {e}"));
    assert!(bad_session.is_some(), "read 失败会话行保留");
    // 好会话事件已清
    let good_rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(good))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询好会话事件行失败: {e}"));
    assert!(good_rows.is_empty(), "好会话事件已归档清理");
}

/// I-3 + I-2：fork Restrict 引用致删源会话行失败时逐会话容错（warn + 跳过，
/// 不中断不重试死循环）；已 put 的归档 ndjson 保留；重试时源会话 read 为空 →
/// 跳过 put 与删行，已有归档不被空文件覆盖。
#[tokio::test]
async fn archive_tolerates_fork_restrict_and_keeps_archive() {
    let (rec, db, storage) = setup_archive().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    insert_user(&db, owner, tenant).await;
    let old = Utc::now() - Duration::days(90);
    // 源会话过期（应归档），但被 fork 子会话 Restrict 引用 → 删行必报 FK 错
    let src = Uuid::now_v7();
    insert_session(&db, src, tenant, owner).await;
    mark_archived(&db, src, old).await;
    let ts = transcript::TranscriptStore::new(db.clone(), storage.clone());
    ts.append(src, &mut vec![user_event("源历史")])
        .await
        .unwrap_or_else(|e| panic!("夹具追加事件失败: {e}"));
    // fork 子会话：活跃（不在归档范围），fork_session_id → src（Restrict 引用）
    let forked = Uuid::now_v7();
    insert_session(&db, forked, tenant, owner).await;
    db_entities::sessions::ActiveModel {
        id: Set(forked),
        fork_session_id: Set(Some(src)),
        fork_ordinal: Set(Some(1)),
        ..Default::default()
    }
    .update(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具建立 fork 引用失败: {e}"));
    let key = format!("archive/sessions/{tenant}/{src}.ndjson");
    let first = rec
        .archive_session_events(Utc::now().to_rfc3339(), 30)
        .await
        .unwrap_or_else(|e| panic!("归档失败: {e}"));
    assert_eq!(first, 0, "删行失败的源会话不计入成功数");
    let src_row = db_entities::sessions::Entity::find_by_id(src)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询源会话行失败: {e}"));
    assert!(src_row.is_some(), "fork Restrict 引用的源会话行保留");
    let bytes = storage
        .get(&key)
        .await
        .unwrap_or_else(|e| panic!("归档 ndjson 应已落储: {e}"));
    assert!(
        String::from_utf8(bytes.to_vec())
            .unwrap_or_default()
            .contains("源历史"),
        "归档内容为事件全集而非空文件"
    );
    // 幂等重试：此时源会话事件已空 → 跳过 put 与删行，归档文件不被覆盖
    let second = rec
        .archive_session_events(Utc::now().to_rfc3339(), 30)
        .await
        .unwrap_or_else(|e| panic!("重试归档失败: {e}"));
    assert_eq!(second, 0);
    let bytes2 = storage
        .get(&key)
        .await
        .unwrap_or_else(|e| panic!("归档文件不得被空归档覆盖: {e}"));
    assert!(
        String::from_utf8(bytes2.to_vec())
            .unwrap_or_default()
            .contains("源历史"),
        "重试后已有归档内容不变"
    );
    let src_events = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(src))
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询源事件行失败: {e}"));
    assert!(src_events.is_empty(), "首轮已删除事件行，重试不新增");
}

/// M-7：retention_days 为 i64 极值时不得 panic（Duration/DateTime 越界饱和）。
#[tokio::test]
async fn archive_extreme_retention_days_does_not_panic() {
    let (rec, _db, _storage) = setup_archive().await;
    let n = rec
        .archive_session_events(Utc::now().to_rfc3339(), i64::MAX)
        .await
        .unwrap_or_else(|e| panic!("极值 retention_days 不得报错: {e}"));
    assert_eq!(n, 0, "饱和 cutoff 下无过期会话");
}

// ---------------------------------------------------------------------------
// 治理审计接线（对账裁定项二）：AdkAuditBridge——框架 AuditTrail 事件到我方
// audit_logs 表的语义映射面（tenant 兜底 / subject 解析 / kind-action 映射 /
// detail 三要素 / digest 口径）。
// ---------------------------------------------------------------------------

use audit::AdkAuditBridge;
// 框架 AuditRecorder trait（bridge.record）——与 http-api 同名 trait 区分，显式引入
use adk_core::audit_log::AuditRecorder as _;

/// 框架 draft 样例（tool_call 决定形态：actor + decision + policy_ref + ext）。
fn draft_with_ext(session: Uuid) -> adk_core::audit_log::AuditRecordDraft {
    adk_core::audit_log::AuditRecordDraft::new(
        adk_core::audit_log::AuditRecordKind::ToolCall,
        "shell",
    )
    .actor(adk_core::audit_log::AuditActor::for_invocation(
        "tenant-app",
        "root",
        "owner-id",
        "inv-1",
    ))
    .args_digest("sha256:abc")
    .decision(adk_core::audit_log::AuditDecision::Allowed)
    .policy_ref("standing")
    .ext("sessionId", serde_json::Value::String(session.to_string()))
    .ext("command", serde_json::Value::String("cargo test".into()))
}

/// kind→resource_type / action→operation / ext.sessionId→resource_id / detail
/// 三要素全量映射断言（租户解析序：actor.tenant 缺省 → ext.sessionId 反查会话行
/// 租户；会话锚点亦缺席兜底 nil——A1 无默认租户，桥不持全局兜底；subject id
/// 非 UUID → user 不落）。
#[tokio::test]
async fn bridge_maps_draft_to_audit_row() {
    let (_rec, db) = setup().await;
    let bridge = AdkAuditBridge::new(std::sync::Arc::new(AuditRecorderImpl::new(db.clone())));
    // 会话锚点种子（FK 链 users → tenants/teams → sessions）：draft 只带
    // ext.sessionId，行租户经会话行反查落库
    let tenant = Uuid::now_v7();
    let session = Uuid::now_v7();
    let owner = Uuid::now_v7();
    insert_user(&db, owner, tenant).await;
    let team = insert_session(&db, session, tenant, owner).await;
    bridge
        .record(draft_with_ext(session))
        .await
        .unwrap_or_else(|e| panic!("bridge 写入失败: {e}"));
    // 无 sessionId、actor.tenant 缺席的第二条（framework derived principal 形态）：
    // 无归属信息可解析 → 兜底 nil
    bridge
        .record(
            adk_core::audit_log::AuditRecordDraft::new(
                adk_core::audit_log::AuditRecordKind::ToolCall,
                "shell",
            )
            .actor(adk_core::audit_log::AuditActor::for_invocation(
                "tenant-app",
                "root",
                "owner-id",
                "inv-2",
            )),
        )
        .await
        .unwrap_or_else(|e| panic!("bridge 写入失败（无会话锚点）: {e}"));
    let rows = db_entities::audit_logs::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"));
    assert_eq!(rows.len(), 2);
    let row = rows
        .iter()
        .find(|r| r.resource_id == Some(session))
        .unwrap_or_else(|| panic!("会话锚点行缺席"));
    assert_eq!(row.operation, "shell", "operation ← 框架 action");
    assert_eq!(row.resource_type, "tool_call", "resource_type ← 框架 kind");
    assert_eq!(
        row.resource_id,
        Some(session),
        "resource_id ← ext.sessionId"
    );
    assert_eq!(
        row.tenant_id, tenant,
        "actor.tenant 缺省 → ext.sessionId 反查会话租户"
    );
    assert_eq!(
        row.team_id,
        Some(team),
        "E 件归属标注 ②：团队归宿随会话锚点一并反查（teamId ← 会话行 team_id）"
    );
    assert_eq!(row.user_id, None, "subject id 非 UUID 不落 user");
    assert_eq!(row.ip, Some("unknown".into()), "框架事件无网络面信息");
    let nil_row = rows
        .iter()
        .find(|r| r.resource_id.is_none())
        .unwrap_or_else(|| panic!("无锚点行缺席"));
    assert_eq!(
        nil_row.tenant_id,
        Uuid::nil(),
        "无会话锚点兜底 nil（桥不持 default_tenant）"
    );
    assert_eq!(
        nil_row.team_id, None,
        "无会话锚点无团队解析面 → teamId None"
    );
    let detail = row
        .detail
        .as_ref()
        .unwrap_or_else(|| panic!("detail 必须有值"));
    assert_eq!(
        detail.get("decision").and_then(|v| v.as_str()),
        Some("allowed")
    );
    assert_eq!(
        detail.get("policy_ref").and_then(|v| v.as_str()),
        Some("standing")
    );
    assert_eq!(
        detail.get("args_digest").and_then(|v| v.as_str()),
        Some("sha256:abc")
    );
    assert_eq!(
        detail.pointer("/ext/command").and_then(|v| v.as_str()),
        Some("cargo test"),
        "ext 原样透传（脱敏在 write 内统一做）"
    );
    assert!(detail.get("actor").is_some(), "actor 溯源落 detail");

    // actor 全字段对齐框架 AuditActor：instance（部署/副本）与 delegationChain
    // （委派链，最外层在前）补齐落 detail——子代理链路审计可溯
    let delegating = adk_core::audit_log::AuditRecordDraft::new(
        adk_core::audit_log::AuditRecordKind::ToolCall,
        "shell",
    )
    .actor(adk_core::audit_log::AuditActor {
        agent: None,
        tenant: None,
        instance: Some("replica-a".into()),
        on_behalf_of: None,
        delegation_chain: vec![adk_core::principal::SubjectRef::human("parent-agent")],
        invocation_id: Some("inv-3".into()),
    })
    .decision(adk_core::audit_log::AuditDecision::Allowed);
    bridge
        .record(delegating)
        .await
        .unwrap_or_else(|e| panic!("bridge 写入失败: {e}"));
    let rows = db_entities::audit_logs::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"));
    let actor_detail = rows[2]
        .detail
        .as_ref()
        .unwrap_or_else(|| panic!("detail 必须有值"));
    assert_eq!(
        actor_detail
            .pointer("/actor/instance")
            .and_then(|v| v.as_str()),
        Some("replica-a"),
        "instance（部署/副本）落 actor"
    );
    assert_eq!(
        actor_detail
            .pointer("/actor/delegationChain/0")
            .map(|v| v.to_string()),
        Some(r#"["human","parent-agent"]"#.to_string()),
        "delegationChain 落 actor（SubjectRef [kind,id] 数组形态）"
    );
}

/// digest 口径：同值稳定（键序无关）、不同值不同、"sha256:" + 64 hex。
#[tokio::test]
async fn bridge_digest_is_stable_sha256() {
    let (_rec, db) = setup().await;
    let bridge = AdkAuditBridge::new(std::sync::Arc::new(AuditRecorderImpl::new(db)));
    let a = bridge.digest(&serde_json::json!({"b": 1, "a": [1, 2]}));
    let b = bridge.digest(&serde_json::json!({"a": [1, 2], "b": 1}));
    assert_eq!(a, b, "同值同摘要（键序无关）");
    assert!(a.starts_with("sha256:") && a.len() == 7 + 64, "{a}");
    assert_ne!(a, bridge.digest(&serde_json::json!({"a": 1})), "异值异摘要");
}

/// actor.tenant 为合法 UUID 时直落该租户（非兜底）；Approval kind 同构映射。
#[tokio::test]
async fn bridge_honors_actor_tenant_uuid() {
    let (_rec, db) = setup().await;
    let actor_tenant = Uuid::now_v7();
    let bridge = AdkAuditBridge::new(std::sync::Arc::new(AuditRecorderImpl::new(db.clone())));
    let draft = adk_core::audit_log::AuditRecordDraft::new(
        adk_core::audit_log::AuditRecordKind::Approval,
        "shell",
    )
    .actor(adk_core::audit_log::AuditActor {
        agent: None,
        tenant: Some(actor_tenant.to_string()),
        instance: None,
        on_behalf_of: Some(adk_core::principal::SubjectRef::human(
            Uuid::now_v7().to_string(),
        )),
        delegation_chain: Vec::new(),
        invocation_id: Some("inv-2".into()),
    })
    .decision(adk_core::audit_log::AuditDecision::Approved);
    bridge
        .record(draft)
        .await
        .unwrap_or_else(|e| panic!("bridge 写入失败: {e}"));
    let rows = db_entities::audit_logs::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败: {e}"));
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].tenant_id, actor_tenant,
        "actor.tenant 合法 UUID 直落"
    );
    assert_eq!(rows[0].resource_type, "approval", "approval kind 同构映射");
    assert_eq!(
        rows[0]
            .detail
            .as_ref()
            .and_then(|d| d.get("decision"))
            .and_then(|v| v.as_str()),
        Some("approved")
    );
    assert!(rows[0].user_id.is_some(), "合法 UUID subject id 落 user");
}
