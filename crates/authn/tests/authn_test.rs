//! 认证域行为测试：本地登录 / JWT 双令牌 / refresh 轮换 / 配对码一次性登录。
//! 测试全程离线（无 OIDC 网络）；夹具用内存 SQLite + 编译期迁移。
use authn::{ACCESS_TTL_SECS, AuthService};
use db_core::Database;
use sea_orm::ActiveModelTrait;
use util_crypto::jwt::JwtIssuer;
use util_crypto::password::hash_password;
use uuid::Uuid;

async fn setup() -> (AuthService, Uuid, Uuid) {
    let db = Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .ok()
    .unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let tenant = Uuid::now_v7();
    let user = Uuid::now_v7();
    let hash = hash_password("s3cret-pw").unwrap_or_default();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 tenants 失败"));
    db_entities::users::ActiveModel {
        id: sea_orm::Set(user),
        tenant_id: sea_orm::Set(tenant),
        username: sea_orm::Set(Some("alice".into())),
        deleted_username: sea_orm::Set(None),
        password_hash: sea_orm::Set(hash),
        display_name: sea_orm::Set("Alice".into()),
        is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        deleted_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 users 失败"));
    (
        AuthService::new(db, JwtIssuer::new(&[9u8; 32])),
        tenant,
        user,
    )
}

#[tokio::test]
async fn login_ok_issues_pair() {
    let (svc, tenant, _) = setup().await;
    let s = svc
        .login(tenant, "alice", "s3cret-pw")
        .await
        .ok()
        .unwrap_or_else(|| panic!("登录失败"));
    assert_eq!(s.token_type, "Bearer");
    assert_eq!(s.expires_in, ACCESS_TTL_SECS);
    assert!(!s.access_token.is_empty() && !s.refresh_token.is_empty());
}

#[tokio::test]
async fn login_wrong_password_unified_message() {
    let (svc, tenant, _) = setup().await;
    let e1 = svc
        .login(tenant, "alice", "wrong")
        .await
        .err()
        .map(util::ErrorEnvelope::from);
    let e2 = svc
        .login(tenant, "nobody", "x")
        .await
        .err()
        .map(util::ErrorEnvelope::from);
    let m1 = e1.map(|e| e.message).unwrap_or_default();
    let m2 = e2.map(|e| e.message).unwrap_or_default();
    assert_eq!(m1, m2, "防探测统一文案：密码错误与用户不存在同消息");
    assert!(!m1.is_empty());
}

#[tokio::test]
async fn verify_access_returns_principal() {
    let (svc, tenant, user) = setup().await;
    let Ok(s) = svc.login(tenant, "alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    let p = svc
        .verify_access(&s.access_token)
        .await
        .ok()
        .unwrap_or_else(|| panic!("校验失败"));
    assert_eq!(p.user_id, user);
    assert_eq!(p.tenant_id, tenant);
    assert!(!p.is_admin);
    assert!(
        svc.verify_access(&s.refresh_token).await.is_err(),
        "refresh 不得当 access 用"
    );
}

#[tokio::test]
async fn refresh_rotates_old_token_invalid() {
    let (svc, tenant, _) = setup().await;
    let Ok(s1) = svc.login(tenant, "alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    let Ok(s2) = svc.refresh(&s1.refresh_token).await else {
        panic!("刷新失败")
    };
    assert_ne!(s1.refresh_token, s2.refresh_token, "必须轮换出新 refresh");
    assert_ne!(s1.access_token, s2.access_token);
    assert!(
        svc.refresh(&s1.refresh_token).await.is_err(),
        "旧 refresh 已被撤销（无黑名单，靠行状态）"
    );
}

#[tokio::test]
async fn refresh_concurrent_replay_rejected_by_cas() {
    let (svc, tenant, _) = setup().await;
    let Ok(s) = svc.login(tenant, "alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    // 并发重放同一 refresh：轮换走 CAS（revoked_at 条件更新），仅一方能置值成功
    let (r1, r2) = tokio::join!(svc.refresh(&s.refresh_token), svc.refresh(&s.refresh_token));
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    assert_eq!(ok_count, 1, "并发重放同一 refresh 必须恰好一方成功");
    // 失败一方为 CAS 拒绝（重放），文案与查无此行一致
    let replay = if r1.is_err() { &r1 } else { &r2 };
    let env = util::ErrorEnvelope::from(
        replay
            .as_ref()
            .err()
            .unwrap_or_else(|| panic!("必有一方失败")),
    );
    assert_eq!(env.message, "refresh 无效", "拒绝原因必须是轮换 CAS 冲突");
    // 成功一方完成轮换：旧令牌不可再用
    let fresh = if r1.is_ok() { &r1 } else { &r2 };
    let fresh = fresh
        .as_ref()
        .ok()
        .unwrap_or_else(|| panic!("必有一方成功"));
    assert_ne!(fresh.refresh_token, s.refresh_token, "轮换出新 refresh");
    assert!(
        svc.refresh(&s.refresh_token).await.is_err(),
        "旧 refresh 已被胜方撤销"
    );
}

#[tokio::test]
async fn logout_revokes_refresh() {
    let (svc, tenant, _) = setup().await;
    let Ok(s) = svc.login(tenant, "alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    svc.logout(&s.refresh_token).await.ok();
    assert!(svc.refresh(&s.refresh_token).await.is_err());
}

#[tokio::test]
async fn pairing_code_then_login_binds_single_user() {
    let (svc, tenant, _) = setup().await;
    let code = svc
        .pairing_code()
        .await
        .ok()
        .unwrap_or_else(|| panic!("取码失败"));
    assert_eq!(code.expires_in_secs, authn::PAIRING_TTL_SECS, "5 分钟时效");
    assert!(code.code.len() >= 6, "配对码为可读短码");
    let s = svc
        .pairing_login(&code.code)
        .await
        .ok()
        .unwrap_or_else(|| panic!("配对登录失败"));
    assert!(!s.access_token.is_empty() && !s.refresh_token.is_empty());
    let p = svc
        .verify_access(&s.access_token)
        .await
        .ok()
        .unwrap_or_else(|| panic!("校验失败"));
    assert_eq!(p.tenant_id, tenant, "绑定到既有本机单用户所在租户");
}

#[tokio::test]
async fn pairing_code_is_single_use() {
    let (svc, _, _) = setup().await;
    let code = svc
        .pairing_code()
        .await
        .ok()
        .unwrap_or_else(|| panic!("取码失败"));
    assert!(svc.pairing_login(&code.code).await.is_ok(), "首次使用成功");
    assert!(
        svc.pairing_login(&code.code).await.is_err(),
        "一次性：二次使用必须拒绝"
    );
    assert!(
        svc.pairing_login("no-such-code").await.is_err(),
        "未知码拒绝"
    );
}

#[tokio::test]
async fn pairing_login_creates_user_when_system_empty() {
    // 不落任何用户：配对登录首次自动创建本机单用户（桌面零配置首启路径）
    let db = Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .ok()
    .unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    let tenant = Uuid::now_v7();
    db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 tenants 失败"));
    let svc = AuthService::new(db, JwtIssuer::new(&[9u8; 32]));
    let code = svc
        .pairing_code()
        .await
        .ok()
        .unwrap_or_else(|| panic!("取码失败"));
    let s = svc
        .pairing_login(&code.code)
        .await
        .ok()
        .unwrap_or_else(|| panic!("空系统配对登录失败"));
    assert!(
        svc.verify_access(&s.access_token).await.is_ok(),
        "自动创建的用户可校验"
    );
}

#[cfg(feature = "oidc")]
mod oidc_stub {
    //! OidcProvider 接口反转验证：trait 可实现、可调用（V1 无默认实现方，
    //! 实现方由 L4 装配层注入——此处仅 stub 证明契约成立）。
    use authn::oidc::{ExternalIdentity, OidcProvider};
    use util::AppResult;

    struct StubProvider;

    impl OidcProvider for StubProvider {
        fn authorize_url(&self, state: &str) -> AppResult<String> {
            Ok(format!("https://idp.example.com/auth?state={state}"))
        }

        fn exchange_code(
            &self,
            _code: &str,
        ) -> futures::future::BoxFuture<'static, AppResult<ExternalIdentity>> {
            Box::pin(async move {
                Ok(ExternalIdentity {
                    provider: "stub".into(),
                    external_id: "ext-1".into(),
                    raw: serde_json::json!({ "sub": "ext-1" }),
                })
            })
        }
    }

    #[tokio::test]
    async fn oidc_trait_is_implementable_and_callable() {
        let p = StubProvider;
        let url = p
            .authorize_url("s1")
            .ok()
            .unwrap_or_else(|| panic!("authorize_url 失败"));
        assert!(url.contains("state=s1"));
        let id = p
            .exchange_code("c1")
            .await
            .ok()
            .unwrap_or_else(|| panic!("exchange_code 失败"));
        assert_eq!(id.provider, "stub");
        assert_eq!(id.external_id, "ext-1");
    }
}
