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
    assert_eq!(cfg.cluster.map(|c| c.seeds.len()).unwrap_or(0), 1);
}

#[test]
fn solo_with_cluster_section_is_error() {
    let bad = "profile = \"solo\"\n[cluster]\nseeds = [\"x:1\"]\n";
    let dir = std::env::temp_dir().join("cfg-test-solo-bad.toml");
    std::fs::write(&dir, bad).ok();
    let cfg = load(Some(dir.to_str().unwrap_or_default())).unwrap_or_default();
    assert!(
        cfg.validate().is_err(),
        "solo 下出现 [cluster] 段必须启动报错"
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
