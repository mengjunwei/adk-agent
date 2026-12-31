// 测试需要临时改写进程环境变量（edition 2024 起 set_var 为 unsafe），仅在本测试 crate 内豁免。
#![allow(unsafe_code)]

use config::{Profile, load};

fn fixture(name: &str) -> String {
    format!("tests/fixtures/{name}")
}

#[test]
fn solo_minimal_zero_config() {
    let cfg = load(fixture("solo-minimal.toml").as_str()).unwrap_or_default();
    assert!(matches!(cfg.profile, Profile::Solo));
    assert!(cfg.validate().is_ok());
    // solo 省略段取默认：SQLite 本地 / 本地盘 / 内存 kv
    assert_eq!(
        cfg.database
            .as_ref()
            .map(|d| d.backend.clone())
            .unwrap_or_default(),
        "sqlite"
    );
}

#[test]
fn cluster_full_parses_and_validates() {
    let cfg = load(fixture("cluster-full.toml").as_str()).unwrap_or_default();
    assert!(matches!(cfg.profile, Profile::Cluster));
    assert!(cfg.validate().is_ok());
}

#[test]
fn solo_with_cluster_section_is_ignored() {
    // P5：chitchat [cluster] 段已退役——结构体无该字段，serde 忽略未知段
    //（存量 toml 兼容：可留可删，装载与校验均不受影响）。
    let text = "profile = \"solo\"\n[cluster]\nseeds = [\"x:1\"]\n";
    let dir = std::env::temp_dir().join("cfg-test-solo-cluster-ignored.toml");
    std::fs::write(&dir, text).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(
        cfg.validate().is_ok(),
        "solo 下遗留 [cluster] 段必须被忽略而非拒绝：{cfg:?}"
    );
}

#[test]
fn cluster_without_database_is_error() {
    let bad = "profile = \"cluster\"\n";
    let dir = std::env::temp_dir().join("cfg-test-cluster-bad.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(cfg.validate().is_err(), "cluster 缺 [database] 必须报错");
}

#[test]
fn env_override_wins() {
    // SAFETY: 单进程测试临时改写 env，测试末尾即恢复；其它并发测试不断言 server.listen，不受影响。
    unsafe {
        std::env::set_var("ADK_SERVER__LISTEN", "127.0.0.1:9999");
    }
    let cfg = load(fixture("solo-minimal.toml").as_str()).unwrap_or_default();
    assert_eq!(cfg.server.listen, "127.0.0.1:9999");
    // SAFETY: 同上，恢复环境。
    unsafe {
        std::env::remove_var("ADK_SERVER__LISTEN");
    }
}

#[test]
fn schema_export_is_valid_json() {
    let s = config::schema_json();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap_or_default();
    assert!(v.get("properties").is_some());
}

/// MySQL 支持已下线（owner 2026-12-31 裁定）：cluster 配 mysql 业务库（含
/// scheduler.enabled 组合）必须在 validate 显式拒绝，文案明确「已下线」并指明
/// 可用后端（postgres）。
#[test]
fn cluster_with_mysql_database_is_rejected_as_retired() {
    let bad = "profile = \"cluster\"\n\
               [database]\nbackend = \"mysql\"\ndsn = \"mysql://u:p@h/db\"\n\
               [storage]\nbackend = \"s3\"\nendpoint = \"http://s\"\nbucket = \"b\"\n\
               [kv]\nbackend = \"redis\"\naddrs = [\"r:1\"]\n\
               [cluster]\nseeds = [\"x:1\"]\n\
               [scheduler]\nenabled = true\n";
    let dir = std::env::temp_dir().join("cfg-test-cluster-sched-mysql.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    let err = cfg
        .validate()
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(
        err.contains("mysql") && err.contains("已下线") && err.contains("postgres"),
        "cluster+mysql 必须显式拒绝（文案指明已下线且给出 postgres）：{err}"
    );
}

/// solo 配 mysql 业务库同样显式拒绝（文案为下线专属文案，而非 solo 通用白名单报错）。
#[test]
fn solo_with_mysql_database_is_rejected_as_retired() {
    let bad = "profile = \"solo\"\n\
               [database]\nbackend = \"mysql\"\ndsn = \"mysql://u:p@h/db\"\n";
    let dir = std::env::temp_dir().join("cfg-test-solo-mysql.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    let err = cfg
        .validate()
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(
        err.contains("mysql") && err.contains("已下线"),
        "solo+mysql 必须显式拒绝（文案指明已下线）：{err}"
    );
}

/// 正例：cluster + scheduler.enabled + postgres 业务库 → validate 通过
/// （schedule store 落共享库；[scheduler] dsn 在 cluster 态不读，缺省值不阻断）。
#[test]
fn cluster_scheduler_with_postgres_database_validates() {
    let ok = "profile = \"cluster\"\n\
              [database]\nbackend = \"postgres\"\ndsn = \"postgres://u:p@h/db\"\n\
              [storage]\nbackend = \"s3\"\nendpoint = \"http://s\"\nbucket = \"b\"\n\
              [kv]\nbackend = \"redis\"\naddrs = [\"r:1\"]\n\
              [cluster]\nseeds = [\"x:1\"]\n\
              [scheduler]\nenabled = true\n";
    let dir = std::env::temp_dir().join("cfg-test-cluster-sched-pg.toml");
    std::fs::write(&dir, ok).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(
        cfg.validate().is_ok(),
        "cluster+postgres+scheduler 必须放行：{:?}",
        cfg.validate().err()
    );
}

/// 向后兼容红线（item 156）：存量 [storage] 无凭据/region 新键必须照常装载，
/// 新字段落 None（不凭空造凭据、不改 IMDS/环境凭据语义）。
#[test]
fn storage_legacy_shape_without_new_keys_loads() {
    let legacy = "profile = \"cluster\"\n\
                  [database]\nbackend = \"postgres\"\ndsn = \"postgres://u:p@h/db\"\n\
                  [storage]\nbackend = \"s3\"\nendpoint = \"http://s:9000\"\nbucket = \"b\"\n\
                  [kv]\nbackend = \"redis\"\naddrs = [\"r:1\"]\n\
                  [cluster]\nseeds = [\"x:1\"]\n";
    let dir = std::env::temp_dir().join("cfg-test-storage-legacy.toml");
    std::fs::write(&dir, legacy).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(
        cfg.validate().is_ok(),
        "存量无新键 [storage] 必须装载并过校验"
    );
    let s = cfg
        .storage
        .as_ref()
        .unwrap_or_else(|| panic!("storage 段缺失"));
    assert!(
        s.access_key_id.is_none() && s.secret_access_key.is_none() && s.region.is_none(),
        "无新键配置的凭据/region 必须为 None：{s:?}"
    );
}

/// 新键（access_key_id/secret_access_key/region）解析进 StorageSection
/// （serde camel 命名关闭——[storage] 段键为 snake_case 原名）。
#[test]
fn storage_s3_credential_and_region_keys_parse() {
    let full = "profile = \"cluster\"\n\
                [database]\nbackend = \"postgres\"\ndsn = \"postgres://u:p@h/db\"\n\
                [storage]\nbackend = \"s3\"\nendpoint = \"http://s:9000\"\nbucket = \"b\"\n\
                access_key_id = \"ak\"\nsecret_access_key = \"sk\"\nregion = \"ap-east-1\"\n\
                [kv]\nbackend = \"redis\"\naddrs = [\"r:1\"]\n\
                [cluster]\nseeds = [\"x:1\"]\n";
    let dir = std::env::temp_dir().join("cfg-test-storage-creds.toml");
    std::fs::write(&dir, full).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(cfg.validate().is_ok());
    let s = cfg
        .storage
        .as_ref()
        .unwrap_or_else(|| panic!("storage 段缺失"));
    assert_eq!(s.access_key_id.as_deref(), Some("ak"));
    assert_eq!(s.secret_access_key.as_deref(), Some("sk"));
    assert_eq!(s.region.as_deref(), Some("ap-east-1"));
}

/// `[retry_reflect]` 段（item193 一档采纳）：解析 + 开启态 `max_retries=0` 拒绝
/// + 关闭态不校验（写段不等于开启，enabled 缺省恒 false）。
#[test]
fn retry_reflect_section_parses_and_zero_rejected_when_enabled() {
    // 开启态合法档：解析落字段且 validate 过
    let ok = "profile = \"solo\"\n[retry_reflect]\nenabled = true\nmax_retries = 2\n";
    let dir = std::env::temp_dir().join("cfg-test-retry-reflect-ok.toml");
    std::fs::write(&dir, ok).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(cfg.retry_reflect.enabled, "enabled=true 解析落段");
    assert_eq!(cfg.retry_reflect.max_retries, 2);
    assert!(cfg.validate().is_ok());

    // 开启态 0 档：validate 显式拒绝（框架 builder InvalidMaxRetries 的前置收口）
    let zero = "profile = \"solo\"\n[retry_reflect]\nenabled = true\nmax_retries = 0\n";
    let dir = std::env::temp_dir().join("cfg-test-retry-reflect-zero.toml");
    std::fs::write(&dir, zero).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    let err = cfg
        .validate()
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(
        err.contains("max_retries"),
        "开启态 max_retries=0 必须拒绝：{err}"
    );

    // 关闭态：enabled 缺省 false，max_retries 任意值不校验（kill switch 默认关）
    let off = "profile = \"solo\"\n[retry_reflect]\nmax_retries = 5\n";
    let dir = std::env::temp_dir().join("cfg-test-retry-reflect-off.toml");
    std::fs::write(&dir, off).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(!cfg.retry_reflect.enabled, "enabled 缺省恒关");
    assert_eq!(cfg.retry_reflect.max_retries, 5);
    assert!(
        cfg.validate().is_ok(),
        "关闭态不校验 max_retries：{:?}",
        cfg.validate().err()
    );
}
