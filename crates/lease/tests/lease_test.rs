//! 租约行为测试：获取/过期抢占/fencing/防误释放（SQLite 下同样成立——设计 §1.2 lease 条目）。
use lease::{LeaseGuard, LeaseStore};
use std::time::Duration;

async fn setup() -> util::AppResult<LeaseStore> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    Ok(LeaseStore::new(db))
}

#[tokio::test]
async fn acquire_then_is_held() {
    let Ok(store) = setup().await else {
        panic!("夹具失败")
    };
    assert!(
        !store.is_held("singleton/audit-partition").await,
        "未获取前不持有"
    );
    let g = store
        .acquire(
            "singleton/audit-partition",
            "node-a",
            Duration::from_secs(60),
        )
        .await
        .ok()
        .flatten();
    assert!(g.is_some(), "首次获取必须成功");
    assert!(store.is_held("singleton/audit-partition").await);
}

#[tokio::test]
async fn second_owner_fails_until_expiry() {
    let Ok(store) = setup().await else {
        panic!("夹具失败")
    };
    store
        .acquire("sess/1", "node-a", Duration::from_secs(60))
        .await
        .ok();
    let b = store
        .acquire("sess/1", "node-b", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    assert!(b.is_none(), "未过期时他人获取必须失败");
    // 过期后可抢占
    store
        .acquire("sess/1-short", "node-a", Duration::from_millis(10))
        .await
        .ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b2 = store
        .acquire("sess/1-short", "node-b", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    assert!(b2.is_some(), "过期租约必须可被抢占");
}

#[tokio::test]
async fn takeover_increments_generation() {
    let Ok(store) = setup().await else {
        panic!("夹具失败")
    };
    store
        .acquire("key/g", "node-a", Duration::from_millis(10))
        .await
        .ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b = store
        .acquire("key/g", "node-b", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    let Some(guard_b) = b else {
        panic!("抢占失败")
    };
    assert_eq!(
        guard_b.generation, 2,
        "generation 单调递增（fencing token）"
    );
}

#[tokio::test]
async fn stale_guard_cannot_renew_or_release() {
    let Ok(store) = setup().await else {
        panic!("夹具失败")
    };
    let a = store
        .acquire("key/fence", "node-a", Duration::from_millis(10))
        .await
        .ok()
        .flatten();
    let Some(guard_a) = a else {
        panic!("获取失败")
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b = store
        .acquire("key/fence", "node-b", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    assert!(b.is_some(), "node-b 抢占成功");
    // 旧持有者 renew：易主后必须失败
    let renewed = store
        .renew(&guard_a, Duration::from_secs(60))
        .await
        .unwrap_or(false);
    assert!(!renewed, "旧 generation 的 renew 必须被拒（fencing）");
    // 旧持有者 release：generation 校验防误释放（不报错、不影响新持有者）
    assert!(store.release(&guard_a).await.is_ok());
    assert!(
        store.is_held("key/fence").await,
        "旧持有者的误释放不得影响新持有者"
    );
}

#[tokio::test]
async fn renew_extends_and_release_frees() {
    let Ok(store) = setup().await else {
        panic!("夹具失败")
    };
    let g = store
        .acquire("key/normal", "node-a", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    let Some(guard) = g else {
        panic!("获取失败")
    };
    assert!(
        store
            .renew(&guard, Duration::from_secs(120))
            .await
            .unwrap_or(false)
    );
    assert!(store.is_held("key/normal").await);
    assert!(store.release(&guard).await.is_ok());
    assert!(!store.is_held("key/normal").await, "释放后不再持有");
    // 释放后他人立即可获取，generation 继续 +1
    let g2 = store
        .acquire("key/normal", "node-b", Duration::from_secs(60))
        .await
        .ok()
        .flatten();
    let Some(guard2) = g2 else {
        panic!("释放后获取失败")
    };
    let expected = LeaseGuard {
        key: "key/normal".into(),
        owner: "node-b".into(),
        generation: guard.generation + 1,
    };
    assert_eq!(
        guard2.generation, expected.generation,
        "释放重取 generation 递增"
    );
}
