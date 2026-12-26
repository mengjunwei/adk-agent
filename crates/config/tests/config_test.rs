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

/// M3 修复回归锁（加载期校验面）：cluster + scheduler.enabled + mysql 业务库必须
/// 在 validate 显式拒绝（schedule store 仅 postgres；不静默不生效）。
#[test]
fn cluster_scheduler_with_mysql_database_is_error() {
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
        err.contains("postgres"),
        "cluster+mysql+scheduler 必须报错且指明 postgres：{err}"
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
