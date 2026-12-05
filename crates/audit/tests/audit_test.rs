//! audit 域集成测试（Task 8 Step 1）：脱敏落库 / 检索过滤 / 会话级 TTL 归档。
//! 夹具沿 artifact_test.rs 惯例：临时文件 SQLite DSN（db-core 读写双池 + WAL，
//! 内存库不可用）、迁移建全表、FK 父行（users）预置。
use audit::{AuditQuery, AuditRecorderImpl};
use chrono::{Duration, Utc};
use http_api::audit::{AuditEntry, AuditRecorder};
use sea_orm::{ActiveModelTrait, Set};
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（artifact_test.rs 同款：UUID 命名防并行互踩）。
async fn setup() -> (AuditRecorderImpl, db_core::Database, Uuid) {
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
    (AuditRecorderImpl::new(db.clone()), db, Uuid::now_v7())
}

/// 审计条目样例（HEAD 协议字段全集，含 Task 7 fix 轮补充的 trace_id/timestamp）。
fn entry(op: &str) -> AuditEntry {
    AuditEntry {
        tenant_id: None,
        user_id: Some(Uuid::now_v7()),
        operation: op.into(),
        resource_type: "sessions".into(),
        resource_id: Some(Uuid::now_v7()),
        detail: Some(serde_json::json!({"note": "联系 a.b@example.com 确认"})),
        ip: "10.0.0.9".into(),
        trace_id: "trace-test-0001".into(),
        timestamp: Utc::now(),
    }
}

#[tokio::test]
async fn record_redacts_detail_and_persists() {
    let (rec, _db, tenant) = setup().await;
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
    assert!(
        detail_json.contains("trace-test-0001"),
        "trace_id 并入 detail 实现串链"
    );
}

#[tokio::test]
async fn query_filters_by_operation_and_user() {
    let (rec, _db, tenant) = setup().await;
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

/// sessions 行夹具（FK：owner_user_id → users，foreign_keys=ON 下需父行在先）。
async fn insert_session(
    db: &db_core::Database,
    id: Uuid,
    tenant: Uuid,
    owner: Uuid,
    archived_at: Option<chrono::DateTime<Utc>>,
) {
    let ts = archived_at.unwrap_or_else(Utc::now);
    db_entities::sessions::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(ts),
        created_at: Set(ts),
        updated_at: Set(ts),
        archived_at: Set(archived_at),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
}

#[tokio::test]
async fn archive_session_events_moves_expired_sessions() {
    // 独立夹具：归档路径需要对象存储
    let file =
        std::env::temp_dir().join(format!("adk-audit-archive-{}.db", Uuid::now_v7().simple()));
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
    let rec = AuditRecorderImpl::with_storage(db.clone(), storage.clone());
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    // FK 父行 users（sessions.owner_user_id 引用）
    db_entities::users::ActiveModel {
        id: Set(owner),
        tenant_id: Set(tenant),
        username: Set(Some("u1".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("u1".into()),
        is_admin: Set(false),
        created_at: Set(Utc::now()),
        deleted_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败: {e}"));
    let ts = transcript::TranscriptStore::new(db.clone(), storage);
    let sid = Uuid::now_v7();
    // 建一个已归档且归档时间早于保留期的会话 + 事件
    let old = Utc::now() - Duration::days(90);
    insert_session(&db, sid, tenant, owner, Some(old)).await;
    ts.append(
        sid,
        &mut vec![transcript::NewSessionEvent {
            kind: 1,
            role: Some(1),
            agent_path: String::new(),
            text: Some("历史消息".into()),
            content_ref: None,
            content_digest: None,
            meta: None,
            input_tokens: None,
            output_tokens: None,
        }],
    )
    .await
    .unwrap_or_else(|e| panic!("夹具追加事件失败: {e}"));
    // 未归档的活跃会话不应被动
    let live = Uuid::now_v7();
    insert_session(&db, live, tenant, owner, None).await;
    ts.append(
        live,
        &mut vec![transcript::NewSessionEvent {
            kind: 1,
            role: Some(1),
            agent_path: String::new(),
            text: Some("live".into()),
            content_ref: None,
            content_digest: None,
            meta: None,
            input_tokens: None,
            output_tokens: None,
        }],
    )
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
