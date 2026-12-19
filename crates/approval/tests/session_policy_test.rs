//! 会话审批策略解析回归（W-NEW-12 批 B 档运行时消费链判据）：
//! sessions.settings.approvalPolicy 显式值原样返回；缺键/缺行回默认 ask_when_needed。
use sea_orm::ConnectionTrait;

async fn fixture() -> (approval::ApprovalGateImpl, db_core::Database) {
    let file =
        std::env::temp_dir().join(format!("adk-policy-{}.db", uuid::Uuid::now_v7().simple()));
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
        .unwrap_or_else(|e| panic!("迁移失败: {e:?}"));
    (approval::ApprovalGateImpl::new(db.clone()), db)
}

async fn seed_session_with_policy(db: &db_core::Database, policy: Option<&str>) -> uuid::Uuid {
    let tid = uuid::Uuid::now_v7().simple().to_string();
    let uid = uuid::Uuid::now_v7().simple().to_string();
    let team = uuid::Uuid::now_v7().simple().to_string();
    let proj = uuid::Uuid::now_v7().simple().to_string();
    let prov = uuid::Uuid::now_v7().simple().to_string();
    let sid = uuid::Uuid::now_v7().simple().to_string();
    let now = "2026-12-19T00:00:00Z";
    let settings = match policy {
        Some(p) => format!("{{\"approvalPolicy\":\"{p}\"}}"),
        None => "{}".to_string(),
    };
    let run = |sql: String| -> uuid::Uuid {
        // 占位：真正执行在下方 match 前逐一进行
        uuid::Uuid::parse_str(&sql).unwrap_or_default()
    };
    let _ = run;
    // 直接顺序执行（ConnectionTrait）
    for sql in [
        format!(
            "INSERT INTO tenants (id, name, brand_ref, created_by, created_at) VALUES (X'{tid}', 'p-t', NULL, NULL, '{now}')"
        ),
        format!(
            "INSERT INTO users (id, username, deleted_username, password_hash, display_name, is_platform_admin, created_at, deleted_at, disabled_at) VALUES (X'{uid}', 'p-owner', NULL, 'x', 'p', 0, '{now}', NULL, NULL)"
        ),
        format!(
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) VALUES (X'{team}', X'{tid}', 'p-team', X'{uid}', '{now}', NULL)"
        ),
        format!(
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, archived_at, created_at, updated_at) VALUES (X'{proj}', X'{tid}', X'{team}', 'p-proj', NULL, X'{uid}', NULL, '{now}', '{now}')"
        ),
        format!(
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, api_key_enc, key_suffix, enabled, owner_user_id) VALUES (X'{prov}', X'{tid}', X'{team}', 'p-prov', 1, 'https://example.invalid', NULL, NULL, 1, X'{uid}')"
        ),
        format!(
            "INSERT INTO sessions (id, tenant_id, team_id, owner_user_id, project_id, provider_id, source, settings, last_active_at, created_at, updated_at) VALUES (X'{sid}', X'{tid}', X'{team}', X'{uid}', X'{proj}', X'{prov}', 1, '{settings}', '{now}', '{now}', '{now}')"
        ),
    ] {
        db.conn()
            .execute_unprepared(&sql)
            .await
            .unwrap_or_else(|e| panic!("播种失败: {e}"));
    }
    uuid::Uuid::parse_str(&sid).unwrap_or_else(|e| panic!("sid 解析失败: {e}"))
}

#[tokio::test]
async fn explicit_policy_echoes_verbatim() {
    let (gate, db) = fixture().await;
    let sid = seed_session_with_policy(&db, Some("always_confirm")).await;
    assert_eq!(
        gate.session_approval_policy(sid).await,
        "always_confirm",
        "显式策略原样返回"
    );
}

#[tokio::test]
async fn missing_key_falls_back_to_default() {
    let (gate, db) = fixture().await;
    let sid = seed_session_with_policy(&db, None).await;
    assert_eq!(
        gate.session_approval_policy(sid).await,
        "ask_when_needed",
        "缺键回默认"
    );
}

#[tokio::test]
async fn missing_session_falls_back_to_default() {
    let (gate, _db) = fixture().await;
    assert_eq!(
        gate.session_approval_policy(uuid::Uuid::now_v7()).await,
        "ask_when_needed",
        "缺行回默认"
    );
}
