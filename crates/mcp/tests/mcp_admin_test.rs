#![cfg(feature = "admin")]

//! mcp-admin 集成测试：CRUD 脱敏往返 / 现场加密解密往返 / bus 失效广播 / probe 未注入运行时行为。
//! 测试全程离线（SQLite + 内存 bus + runtime=None，不起真 MCP 服务）；夹具用临时文件 SQLite——
//! 内存库每连接独立，db-core 读写双池会拿到空库（镜像 session_test 夹具口径）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use mcp::admin::{McpAdminService, McpServerInput, McpServerPatch};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// 固定主密钥测试桩（字节等价 "0102".repeat(16)；不直接用 EnvKeyProvider+环境变量——
/// edition 2024 下 std::env::set_var 为 unsafe 且并行测试进程内写 env 存在数据竞争）。
struct FixedKey;

impl util::crypto::KeyProvider for FixedKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x01 } else { 0x02 };
        }
        Ok(k)
    }
}

/// 与 FixedKey 字节不同的密钥桩（制造解密失败：密钥不匹配 → envelope open 报错）。
struct WrongKey;

impl util::crypto::KeyProvider for WrongKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x03 } else { 0x04 };
        }
        Ok(k)
    }
}

fn input(slug: &str) -> McpServerInput {
    let mut env = HashMap::new();
    env.insert("API_TOKEN".to_string(), "sk-secret-value-123".to_string());
    McpServerInput {
        slug: slug.into(),
        display_name: format!("{slug} 显示名"),
        transport: 1,
        command: Some("npx".into()),
        args: vec!["-y".into(), "mcp-server-fetch".into()],
        env,
        base_url: None,
        headers: HashMap::new(),
        enabled: true,
    }
}

async fn connect_db() -> db_core::Database {
    let file = std::env::temp_dir().join(format!("adk-mcp-admin-{}.db", Uuid::now_v7().simple()));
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
    db
}

/// runtime=None：单测不触运行时探测；key 可注入（WrongKey 制造解密失败场景）。
fn make_service(db: db_core::Database, key: Arc<dyn util::crypto::KeyProvider>) -> McpAdminService {
    McpAdminService::new(
        db,
        None,
        bus::EventBus::new(Arc::new(kv_core::memory::MemoryPubSub::new(64))),
        key,
    )
}

/// 夹具组织：租户 + 属主用户 + 团队行（mcp_servers 的 team_id / owner_user_id 外键）。
/// 返回 (团队, 属主)。
async fn seed_org(db: &db_core::Database, tenant: Uuid) -> (Uuid, Uuid) {
    let owner = Uuid::now_v7();
    let db_entities::fixtures::Org { team, .. } =
        db_entities::fixtures::seed_org(db.conn(), tenant, owner, false).await;
    (team, owner)
}

/// 夹具：(服务, 租户, 团队, 属主)。
async fn setup() -> (McpAdminService, Uuid, Uuid, Uuid) {
    let db = connect_db().await;
    let tenant = Uuid::now_v7();
    let (team, owner) = seed_org(&db, tenant).await;
    let svc = make_service(db, Arc::new(FixedKey));
    (svc, tenant, team, owner)
}

/// http 传输输入基座（base_url 必填；headers/env 按用例填）。
fn http_input(slug: &str) -> McpServerInput {
    let mut inp = input(slug);
    inp.transport = 2;
    inp.command = None;
    inp.base_url = Some("https://mcp.example.com".into());
    inp
}

#[tokio::test]
async fn upsert_then_list_masks_secrets() {
    let (svc, tenant, team, owner) = setup().await;
    svc.upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].slug, "fetch");
    assert_eq!(
        list[0].env_mask,
        vec!["API_TOKEN".to_string()],
        "仅回环境变量键名"
    );
    assert!(
        !serde_json::to_string(&list[0])
            .unwrap_or_default()
            .contains("sk-secret-value-123"),
        "密文不得回显明文"
    );
}

#[tokio::test]
async fn get_config_decrypts_roundtrip() {
    let (svc, tenant, team, owner) = setup().await;
    svc.upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let cfg = svc
        .get_config(tenant, "fetch")
        .await
        .unwrap_or_else(|e| panic!("解密失败: {e}"));
    assert_eq!(
        cfg.env.get("API_TOKEN").map(|s| s.as_str()),
        Some("sk-secret-value-123")
    );
    assert_eq!(cfg.command, Some("npx".into()));
}

#[tokio::test]
async fn patch_broadcasts_invalidation() {
    let (svc, tenant, team, owner) = setup().await;
    let id = svc
        .upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let mut rx = svc
        .bus()
        .subscribe_invalidations(tenant)
        .await
        .unwrap_or_else(|e| panic!("订阅失败: {e}"));
    svc.patch(
        tenant,
        id,
        McpServerPatch {
            command: Some("node".into()),
            args: None,
            env: None,
            base_url: None,
            headers: None,
            enabled: Some(false),

            display_name: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("patch 失败: {e}"));
    // publish 后经 spawn 的 pump 任务转发——publish 返回不等于消息已入 mpsc，带超时接收防假红
    let keys = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap_or_default()
        .unwrap_or_default();
    assert!(
        keys.iter().any(|k| k.contains("mcp_servers")),
        "变更必须经 bus 失效广播：{keys:?}"
    );
    let cfg = svc
        .get_config(tenant, "fetch")
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert!(!cfg.enabled, "patch 生效");
    assert_eq!(cfg.command, Some("node".into()));
}

#[tokio::test]
async fn probe_unknown_server_is_not_found() {
    let (svc, tenant, _team, _owner) = setup().await;
    let err = svc
        .probe(tenant, Uuid::now_v7())
        .await
        .err()
        .unwrap_or_else(|| panic!("未知 server 必须报错"));
    let env = util::ErrorEnvelope::from(err);
    assert_eq!(env.code, util::ErrorCode::RESOURCE_NOT_FOUND);
}

// ---- I1：slug 写入侧内核规则对齐（[a-z0-9_-]{1,64} 且禁 `__`）----

#[tokio::test]
async fn upsert_rejects_slug_violating_kernel_rule() {
    let (svc, tenant, team, owner) = setup().await;
    // 含 `__`（命名空间分界歧义）与大写（不在 [a-z0-9_-] 集合）两类违例
    for slug in ["my__fetch", "Fetch"] {
        let err = svc
            .upsert(tenant, team, owner, input(slug))
            .await
            .err()
            .unwrap_or_else(|| panic!("slug `{slug}` 须被内核规则拒绝"));
        assert!(
            matches!(&err, util::AppError::Invalid(_)),
            "slug `{slug}` 须报 Invalid，实际 {err:?}"
        );
    }
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert!(list.is_empty(), "非法 slug 不得入库：{list:?}");
}

// ---- I2：load_enabled_configs 解密失败可观测（失败清单 + 告警）----

#[tokio::test]
async fn load_enabled_configs_reports_decrypt_failures() {
    let db = connect_db().await;
    let svc = make_service(db.clone(), Arc::new(FixedKey));
    let tenant = Uuid::now_v7();
    let (team, owner) = seed_org(&db, tenant).await;
    svc.upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    svc.upsert(tenant, team, owner, input("shell"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    // 同库换钥匙：密钥不匹配 → 全部行解密失败
    let svc_wrong = make_service(db, Arc::new(WrongKey));
    let (configs, failed) = svc_wrong
        .load_enabled_configs(team)
        .await
        .unwrap_or_else(|e| panic!("load_enabled_configs 失败: {e}"));
    assert!(configs.is_empty(), "解密失败的行不得进结果集：{configs:?}");
    assert_eq!(failed.len(), 2, "失败清单须含全部解密失败行：{failed:?}");
    assert!(
        failed.contains(&"fetch".to_string()) && failed.contains(&"shell".to_string()),
        "失败清单记 slug：{failed:?}"
    );
    // 正钥 service 同库读取正常（失败与密钥相关而非数据相关）
    let (ok_configs, ok_failed) = svc
        .load_enabled_configs(team)
        .await
        .unwrap_or_else(|e| panic!("load_enabled_configs 失败: {e}"));
    assert_eq!(ok_configs.len(), 2);
    assert!(ok_failed.is_empty(), "正钥下无失败行：{ok_failed:?}");
}

// ---- M3：Authorization 存裸 token（写入侧剥 Bearer 前缀）----

#[tokio::test]
async fn authorization_header_stored_as_bare_token() {
    let (svc, tenant, team, owner) = setup().await;
    let mut inp = http_input("http-svc");
    inp.headers
        .insert("Authorization".to_string(), "Bearer sk-abc".to_string());
    svc.upsert(tenant, team, owner, inp)
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let cfg = svc
        .get_config(tenant, "http-svc")
        .await
        .unwrap_or_else(|e| panic!("get_config 失败: {e}"));
    assert_eq!(
        cfg.headers.get("Authorization").map(|s| s.as_str()),
        Some("sk-abc"),
        "写入侧剥离 Bearer 前缀存裸 token"
    );
    let mcp::McpTransport::Http { auth, .. } = cfg.to_kernel_config().transport else {
        panic!("须为 Http 传输，实际 {:?}", cfg.transport);
    };
    assert!(
        matches!(auth, mcp::McpAuth::Bearer { ref token } if token == "sk-abc"),
        "折叠后单 Bearer 前缀语义（防 Bearer Bearer x 双前缀），实际 {auth:?}"
    );
}

// ---- M4：多头折叠确定性（无 Authorization 时按头名字典序取首）----

#[tokio::test]
async fn multi_headers_fold_picks_first_sorted() {
    let (svc, tenant, team, owner) = setup().await;
    let mut inp = http_input("multi-head");
    inp.headers
        .insert("Z-Api-Key".to_string(), "z-value".to_string());
    inp.headers
        .insert("A-Api-Key".to_string(), "a-value".to_string());
    svc.upsert(tenant, team, owner, inp)
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let cfg = svc
        .get_config(tenant, "multi-head")
        .await
        .unwrap_or_else(|e| panic!("get_config 失败: {e}"));
    // 多次折叠结果须恒为字典序首（HashMap 遍历无序，不排序则选择不确定）
    for _ in 0..8 {
        let mcp::McpTransport::Http { auth, .. } = cfg.to_kernel_config().transport else {
            panic!("须为 Http 传输");
        };
        assert!(
            matches!(
                auth,
                mcp::McpAuth::ApiKey { ref header, ref value }
                if header == "A-Api-Key" && value == "a-value"
            ),
            "多头折叠须取字典序首，实际 {auth:?}"
        );
    }
}

// ---- M5：delete 对齐 NotFound（租户归属 + 存在性）----

#[tokio::test]
async fn delete_unknown_or_cross_tenant_is_not_found() {
    let (svc, tenant, team, owner) = setup().await;
    let id = svc
        .upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let other_tenant = Uuid::now_v7();
    let err = svc
        .delete(other_tenant, id)
        .await
        .err()
        .unwrap_or_else(|| panic!("跨租户删除必须报错"));
    assert_eq!(
        util::ErrorEnvelope::from(err).code,
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "跨租户删除报 3002，与 patch/probe 一致"
    );
    let err = svc
        .delete(tenant, Uuid::now_v7())
        .await
        .err()
        .unwrap_or_else(|| panic!("删除未存在 id 必须报错"));
    assert_eq!(
        util::ErrorEnvelope::from(err).code,
        util::ErrorCode::RESOURCE_NOT_FOUND
    );
    svc.delete(tenant, id)
        .await
        .unwrap_or_else(|e| panic!("归属租户删除失败: {e}"));
    let err = svc
        .delete(tenant, id)
        .await
        .err()
        .unwrap_or_else(|| panic!("重复删除必须报错"));
    assert_eq!(
        util::ErrorEnvelope::from(err).code,
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "重复删除不再静默成功"
    );
}

// ---- M8：upsert 更新分支 / 租户隔离 / patch 重加密分支 ----

#[tokio::test]
async fn upsert_same_slug_updates_in_place() {
    let (svc, tenant, team, owner) = setup().await;
    let id1 = svc
        .upsert(tenant, team, owner, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let mut inp2 = input("fetch");
    inp2.command = Some("node".into());
    let mut env2 = HashMap::new();
    env2.insert("API_TOKEN".to_string(), "sk-new-value".to_string());
    inp2.env = env2;
    let id2 = svc
        .upsert(tenant, team, owner, inp2)
        .await
        .unwrap_or_else(|e| panic!("二次 upsert 失败: {e}"));
    assert_eq!(id2, id1, "同 slug 覆盖返回同 id");
    let list = svc
        .list(team)
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    assert_eq!(list.len(), 1, "同 slug 覆盖不新增行");
    let cfg = svc
        .get_config(tenant, "fetch")
        .await
        .unwrap_or_else(|e| panic!("get_config 失败: {e}"));
    assert_eq!(cfg.command, Some("node".into()), "覆盖后 command 为新值");
    assert_eq!(
        cfg.env.get("API_TOKEN").map(|s| s.as_str()),
        Some("sk-new-value"),
        "覆盖后 env 为新值"
    );
}

#[tokio::test]
async fn cross_tenant_get_and_probe_are_not_found() {
    let (svc, tenant_a, team_a, owner_a) = setup().await;
    let id = svc
        .upsert(tenant_a, team_a, owner_a, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let tenant_b = Uuid::now_v7();
    let err = svc
        .get_config(tenant_b, "fetch")
        .await
        .err()
        .unwrap_or_else(|| panic!("跨租户 get_config 必须报错"));
    assert_eq!(
        util::ErrorEnvelope::from(err).code,
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "B 租户以同 slug 读取 A 租户配置须 NotFound"
    );
    let err = svc
        .probe(tenant_b, id)
        .await
        .err()
        .unwrap_or_else(|| panic!("跨租户 probe 必须报错"));
    assert_eq!(
        util::ErrorEnvelope::from(err).code,
        util::ErrorCode::RESOURCE_NOT_FOUND,
        "B 租户 probe A 租户 id 须 NotFound"
    );
}

#[tokio::test]
async fn patch_reencrypts_env_and_headers() {
    let (svc, tenant, team, owner) = setup().await;
    let id = svc
        .upsert(tenant, team, owner, http_input("http-svc"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let mut env = HashMap::new();
    env.insert("NEW_TOKEN".to_string(), "sk-patched-env".to_string());
    let mut headers = HashMap::new();
    headers.insert("X-Api-Key".to_string(), "patched-key".to_string());
    svc.patch(
        tenant,
        id,
        McpServerPatch {
            env: Some(env),
            headers: Some(headers),
            ..Default::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("patch 失败: {e}"));
    let cfg = svc
        .get_config(tenant, "http-svc")
        .await
        .unwrap_or_else(|e| panic!("get_config 失败: {e}"));
    assert_eq!(
        cfg.env.get("NEW_TOKEN").map(|s| s.as_str()),
        Some("sk-patched-env"),
        "patch 后 env 重加密可解出新值"
    );
    assert_eq!(
        cfg.headers.get("X-Api-Key").map(|s| s.as_str()),
        Some("patched-key"),
        "patch 后 headers 重加密可解出新值"
    );
}
