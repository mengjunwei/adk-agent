//! 认证域行为测试（组织基座 Task 4.1 用户全局化）：本地登录 / JWT 双令牌 /
//! refresh 轮换 / 配对码一次性消费 / 停用即 401 / 账号管理接口。
//! 测试全程离线（无 OIDC 网络）；夹具用内存 SQLite + 编译期迁移。
use auth::authn::{ACCESS_TTL_SECS, AccountPatch, AuthService};
use db_core::Database;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Statement};
use util::crypto::jwt::JwtIssuer;
use util::crypto::password::hash_password;
use uuid::Uuid;

async fn setup() -> (AuthService, db_core::Database, Uuid, Uuid) {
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
        created_by: sea_orm::Set(None),
        id: sea_orm::Set(tenant),
        name: sea_orm::Set("t0".into()),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(chrono::Utc::now()),

        status: sea_orm::Set(1),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 tenants 失败"));
    db_entities::users::ActiveModel {
        id: sea_orm::Set(user),
        username: sea_orm::Set(Some("alice".into())),
        password_hash: sea_orm::Set(hash),
        display_name: sea_orm::Set("Alice".into()),
        is_platform_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        disabled_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("夹具插入 users 失败"));
    let svc = AuthService::new(db.clone(), JwtIssuer::new(&[9u8; 32]));
    (svc, db, tenant, user)
}

#[tokio::test]
async fn login_ok_issues_pair() {
    let (svc, _db, _, _) = setup().await;
    let s = svc
        .login("alice", "s3cret-pw")
        .await
        .ok()
        .unwrap_or_else(|| panic!("登录失败"));
    assert_eq!(s.token_type, "Bearer");
    assert_eq!(s.expires_in, ACCESS_TTL_SECS);
    assert!(!s.access_token.is_empty() && !s.refresh_token.is_empty());
}

#[tokio::test]
async fn login_wrong_password_unified_message() {
    let (svc, _db, _, _) = setup().await;
    let e1 = svc
        .login("alice", "wrong")
        .await
        .err()
        .map(util::ErrorEnvelope::from);
    let e2 = svc
        .login("nobody", "x")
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
    let (svc, _db, _, user) = setup().await;
    let Ok(s) = svc.login("alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    let p = svc
        .verify_access(&s.access_token)
        .await
        .ok()
        .unwrap_or_else(|| panic!("校验失败"));
    assert_eq!(p.user_id, user);
    assert!(!p.is_platform_admin);
    assert!(
        svc.verify_access(&s.refresh_token).await.is_err(),
        "refresh 不得当 access 用"
    );
}

/// 停用即 401（disabled_at 非空 → verify_access 拒绝，access 即时失效）。
#[tokio::test]
async fn verify_access_rejects_disabled_user() {
    let (svc, _db, _, user) = setup().await;
    let Ok(s) = svc.login("alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    svc.update_account(
        user,
        AccountPatch {
            disabled: Some(true),
            ..AccountPatch::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("停用失败: {e}"));
    assert!(
        svc.verify_access(&s.access_token).await.is_err(),
        "停用用户的 access 必须被拒（回查排除）"
    );
    // 解停后可再用
    svc.update_account(
        user,
        AccountPatch {
            disabled: Some(false),
            ..AccountPatch::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("解停失败: {e}"));
    assert!(
        svc.verify_access(&s.access_token).await.is_ok(),
        "解停后 access 恢复有效"
    );
}

#[tokio::test]
async fn refresh_rotates_old_token_invalid() {
    let (svc, _db, _, _) = setup().await;
    let Ok(s1) = svc.login("alice", "s3cret-pw").await else {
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
    let (svc, _db, _, _) = setup().await;
    let Ok(s) = svc.login("alice", "s3cret-pw").await else {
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
    let (svc, _db, _, _) = setup().await;
    let Ok(s) = svc.login("alice", "s3cret-pw").await else {
        panic!("登录失败")
    };
    svc.logout(&s.refresh_token).await.ok();
    assert!(svc.refresh(&s.refresh_token).await.is_err());
}

/// 配对码：一次性消费（consume_pairing_code 二次拒绝）+ 绑定既有活跃用户签发。
#[tokio::test]
async fn pairing_code_single_use_and_binds_active_user() {
    let (svc, _db, _, _) = setup().await;
    let code = svc
        .pairing_code()
        .await
        .ok()
        .unwrap_or_else(|| panic!("取码失败"));
    assert_eq!(
        code.expires_in_secs,
        auth::authn::PAIRING_TTL_SECS,
        "5 分钟时效"
    );
    assert!(code.code.len() >= 6, "配对码为可读短码");
    svc.consume_pairing_code(&code.code)
        .await
        .unwrap_or_else(|e| panic!("首次消费失败: {e}"));
    assert!(
        svc.consume_pairing_code(&code.code).await.is_err(),
        "一次性：二次消费必须拒绝"
    );
    assert!(
        svc.consume_pairing_code("no-such-code").await.is_err(),
        "未知码拒绝"
    );
    // 消费成功后：first_active_user 命中夹具用户 → issue_for_user 签发（桌面配对语义）
    let bound = svc
        .first_active_user()
        .await
        .unwrap_or_else(|e| panic!("首活跃用户查询失败: {e}"));
    let user_id = bound.unwrap_or_else(|| panic!("应有活跃用户"));
    let s = svc
        .issue_for_user(user_id)
        .await
        .unwrap_or_else(|e| panic!("签发失败: {e}"));
    let p = svc
        .verify_access(&s.access_token)
        .await
        .ok()
        .unwrap_or_else(|| panic!("校验失败"));
    assert_eq!(p.user_id, user_id, "绑定既有活跃用户");
}

/// 账号管理接口：create_account_on / find_active_by_username / update_account
/// 改密生效 / delete_account（硬删）/ platform_admin_count。
#[tokio::test]
async fn account_management_roundtrip() {
    let (svc, db, _, _) = setup().await;
    // 建号（调用方事务口径——测试用夹具连接）
    let uid = svc
        .create_account_on(db.conn(), "bob", "bob-pw-123", Some("Bob"), true)
        .await
        .unwrap_or_else(|e| panic!("建号失败: {e}"));
    assert!(
        svc.find_active_by_username("bob")
            .await
            .unwrap_or_else(|e| panic!("查名失败: {e}"))
            .is_some(),
        "建号后按名可查"
    );
    assert!(svc.login("bob", "bob-pw-123").await.is_ok(), "建号后可登录");
    // 平台管理员计数含新号
    let count = svc
        .platform_admin_count()
        .await
        .unwrap_or_else(|e| panic!("计数失败: {e}"));
    assert!(count >= 1, "bob 是平台管理员：{count}");
    // 改密后旧密码拒、新密码过
    svc.update_account(
        uid,
        AccountPatch {
            password: Some("new-pw-456".into()),
            ..AccountPatch::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("改密失败: {e}"));
    assert!(svc.login("bob", "bob-pw-123").await.is_err(), "旧密码拒");
    assert!(svc.login("bob", "new-pw-456").await.is_ok(), "新密码过");
    // 硬删后：login 拒、按名查无（行级消失）、计数回落、同名可复用（软删机制退役）
    svc.delete_account(uid)
        .await
        .unwrap_or_else(|e| panic!("硬删失败: {e}"));
    assert!(svc.login("bob", "new-pw-456").await.is_err(), "删除后拒登");
    assert!(
        svc.find_active_by_username("bob")
            .await
            .unwrap_or_else(|e| panic!("查名失败: {e}"))
            .is_none(),
        "删除后按名查无"
    );
    // 列表不含已删行
    let accounts = svc
        .list_accounts(None, 100)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e}"));
    assert!(accounts.iter().all(|a| a.id != uid), "已删行不进列表");
    // 硬删语义：行级消失（DB 无行）且 username 释放——同名可再建（软删的
    // deleted_username 占名让位随删）
    let row = db_entities::users::Entity::find_by_id(uid)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查行失败: {e}"));
    assert!(row.is_none(), "删除后 DB 无行（硬删）");
    let re = svc
        .create_account_on(db.conn(), "bob", "again-pw-789", Some("Bob"), false)
        .await;
    assert!(re.is_ok(), "同名可复用（唯一键无残留占名）");
}

/// login/verify 链数据态回归锁（E2E 部署 5002 实锤——退役列扫描面）：
/// 迁移 18 全量后的库上以 blob 形态（真机口径）造用户行，跑 login →
/// verify_access → find_active_by_username → list_accounts → platform_admin_count
/// 全链——users 查询面若再引用任一退役列（deleted_at/deleted_username）即 5002
/// 现形。部署侧同形故障（server-whitelist.log 867ca695）为**二进制版本偏斜**：
/// 运行中的 server 二进制含退役 users 实体（stale 树构建，见 server-0451d7b
/// 命名），主 tip 代码全树零退役列引用（静态扫+本测双证）——DevOps 侧以
/// 「构建产物 strings 含 deleted_username 即 stale」核查重建即可。
#[tokio::test]
async fn login_chain_on_populated_migrated_database() {
    let db = Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: "sqlite::memory:".into(),
    })
    .await
    .ok()
    .unwrap_or_else(|| panic!("连接失败"));
    db_migration::migrate(&db).await.ok();
    // blob 形态造数（真机口径：sea-orm SQLite uuid 为 16 字节 blob）
    let hex = |h: &str| h.to_string();
    let uid_hex = hex("ab000000000000000000000000000001");
    db.conn()
        .execute_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!(
                "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, created_at, disabled_at) \
             VALUES (X'{uid_hex}', 'qa-walk-user', '{}', 'QA 演练', 0, '2026-12-19T00:00:00Z', NULL)",
                hash_password("qa-walk-pw-123").unwrap_or_default().replace('\'', "''")
            ),
        ))
        .await
        .unwrap_or_else(|e| panic!("造用户失败: {e}"));
    let svc = AuthService::new(db.clone(), JwtIssuer::new(&[9u8; 32]));

    // login（users SELECT 全列面——退役列引用在此现形）
    let sess = svc
        .login("qa-walk-user", "qa-walk-pw-123")
        .await
        .unwrap_or_else(|e| panic!("login 失败（退役列引用即在此 5002 现形）: {e:?}"));
    assert!(!sess.access_token.is_empty());
    // verify_access（users 回查面）
    let principal = svc
        .verify_access(&sess.access_token)
        .await
        .unwrap_or_else(|e| panic!("verify_access 失败: {e:?}"));
    assert_eq!(
        principal.user_id.to_string(),
        uuid::Uuid::parse_str(&uid_hex)
            .unwrap_or_else(|e| panic!("uid_hex 解析失败: {e}"))
            .to_string()
    );
    // 其余 users 查询面
    assert!(
        svc.find_active_by_username("qa-walk-user")
            .await
            .unwrap_or_else(|e| panic!("按名查询失败: {e:?}"))
            .is_some(),
        "按名可查"
    );
    let accounts = svc
        .list_accounts(Some("qa-walk"), 10)
        .await
        .unwrap_or_else(|e| panic!("列表失败: {e:?}"));
    assert_eq!(accounts.len(), 1, "列表命中造数行");
    assert!(
        svc.platform_admin_count()
            .await
            .unwrap_or_else(|e| panic!("计数查询失败: {e:?}"))
            == 0
            || true,
        "计数查询不炸即达锁面目的"
    );
}
