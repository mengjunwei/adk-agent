//! ObjectStorage 行为测试（local 后端 + 临时根目录；s3 后端在三库矩阵 CI 之外由
//! 第 5 份装配计划的 RustFS 集成测试覆盖）。
use std::time::Duration;
use transcript::storage::ObjectStorage;

fn local_cfg(root: &std::path::Path) -> config::StorageSection {
    config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    }
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "adk-store-test-{}-{tag}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&p).ok();
    p
}

#[test]
fn normalize_key_rejects_traversal_and_absolute() {
    assert!(transcript::storage::normalize_key("events/abc/def.bin").is_ok());
    assert!(
        transcript::storage::normalize_key("../etc/passwd").is_err(),
        "禁路径穿越"
    );
    assert!(
        transcript::storage::normalize_key("/abs/path").is_err(),
        "禁绝对路径"
    );
    assert!(
        transcript::storage::normalize_key("a\\b").is_err(),
        "禁反斜杠"
    );
    assert!(transcript::storage::normalize_key("").is_err(), "禁空 key");
    let long = "x".repeat(513);
    assert!(
        transcript::storage::normalize_key(&long).is_err(),
        "禁超长 key"
    );
}

#[test]
fn event_key_is_content_addressed() {
    let sid = uuid::Uuid::now_v7();
    let k = transcript::storage::event_key(sid, "deadbeef");
    assert_eq!(k, format!("events/{sid}/deadbeef.bin"));
    assert!(transcript::storage::normalize_key(&k).is_ok());
}

#[tokio::test]
async fn put_get_roundtrip_and_exists_delete() {
    let root = temp_root("roundtrip");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else {
        panic!("local 后端构造失败")
    };
    let put = store.put("events/s1/aa.bin", b"hello").await;
    assert!(put.is_ok());
    assert!(store.exists("events/s1/aa.bin").await.unwrap_or(false));
    let got = store.get("events/s1/aa.bin").await.unwrap_or_default();
    assert_eq!(&got[..], b"hello");
    assert!(store.delete("events/s1/aa.bin").await.is_ok());
    assert!(!store.exists("events/s1/aa.bin").await.unwrap_or(true));
    // 不存在的对象 get 报错（9102 语义）
    assert!(store.get("events/s1/aa.bin").await.is_err());
}

#[tokio::test]
async fn unknown_backend_is_rejected() {
    let cfg = config::StorageSection {
        backend: "ftp".into(),
        endpoint: String::new(),
        bucket: String::new(),
        ..Default::default()
    };
    assert!(ObjectStorage::new(&cfg).is_err());
}

#[tokio::test]
async fn scan_orphans_respects_safe_window() {
    let root = temp_root("gc");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else {
        panic!("local 后端构造失败")
    };
    store.put("events/s1/old.bin", b"old").await.ok();
    store.put("events/s1/new.bin", b"new").await.ok();
    // 安全窗 0：两个对象都超窗（水位线全部命中）；安全窗极大：全部保留
    let all = store
        .scan_orphans(Duration::from_secs(0))
        .await
        .unwrap_or_default();
    assert_eq!(all.len(), 2, "零安全窗应命中全部对象");
    let none = store
        .scan_orphans(Duration::from_secs(60 * 60 * 24 * 365))
        .await
        .unwrap_or_default();
    assert!(none.is_empty(), "一年安全窗内不应有孤儿候选");
}

#[tokio::test]
async fn purge_removes_only_listed_keys() {
    let root = temp_root("purge");
    let Ok(store) = ObjectStorage::new(&local_cfg(&root)) else {
        panic!("local 后端构造失败")
    };
    store.put("events/s1/a.bin", b"a").await.ok();
    store.put("events/s1/b.bin", b"b").await.ok();
    let n = store
        .purge(&["events/s1/a.bin".to_string()])
        .await
        .unwrap_or(0);
    assert_eq!(n, 1);
    assert!(!store.exists("events/s1/a.bin").await.unwrap_or(true));
    assert!(
        store.exists("events/s1/b.bin").await.unwrap_or(false),
        "未列入 purge 清单的对象不受影响"
    );
}
