//! mcp-admin 集成测试：CRUD 脱敏往返 / 现场加密解密往返 / bus 失效广播 / probe 未注入运行时行为。
//! 测试全程离线（SQLite + 内存 bus + runtime=None，不起真 MCP 服务）；夹具用临时文件 SQLite——
//! 内存库每连接独立，db-core 读写双池会拿到空库（镜像 session_test 夹具口径）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use mcp_admin::{McpAdminService, McpServerInput, McpServerPatch};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// 固定主密钥测试桩（字节等价 "0102".repeat(16)；不直接用 EnvKeyProvider+环境变量——
/// edition 2024 下 std::env::set_var 为 unsafe 且并行测试进程内写 env 存在数据竞争）。
struct FixedKey;

impl util_crypto::KeyProvider for FixedKey {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x01 } else { 0x02 };
        }
        Ok(k)
    }
}

fn input(slug: &str) -> McpServerInput {
    let mut env = HashMap::new();
    env.insert("API_TOKEN".to_string(), "sk-secret-value-123".to_string());
    McpServerInput {
        slug: slug.into(),
        transport: 1,
        command: Some("npx".into()),
        args: vec!["-y".into(), "mcp-server-fetch".into()],
        env,
        base_url: None,
        headers: HashMap::new(),
        enabled: true,
    }
}

async fn setup() -> (McpAdminService, Uuid) {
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
    // runtime=None：单测不触运行时探测
    let svc = McpAdminService::new(
        db,
        None,
        bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64))),
        Arc::new(FixedKey),
    );
    (svc, Uuid::now_v7())
}

#[tokio::test]
async fn upsert_then_list_masks_secrets() {
    let (svc, tenant) = setup().await;
    svc.upsert(tenant, input("fetch"))
        .await
        .unwrap_or_else(|e| panic!("upsert 失败: {e}"));
    let list = svc
        .list(tenant)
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
    let (svc, tenant) = setup().await;
    svc.upsert(tenant, input("fetch"))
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
    let (svc, tenant) = setup().await;
    let id = svc
        .upsert(tenant, input("fetch"))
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
    let (svc, tenant) = setup().await;
    let err = svc
        .probe(tenant, Uuid::now_v7())
        .await
        .err()
        .unwrap_or_else(|| panic!("未知 server 必须报错"));
    let env = util::ErrorEnvelope::from(err);
    assert_eq!(env.code, util::ErrorCode::RESOURCE_NOT_FOUND);
}
