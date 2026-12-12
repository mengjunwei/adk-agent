//! SessionLease 框架桥接契约测试（SQLite 真库——`adk_session::SqliteLeaseStore`）。
//!
//! 哨兵语义（直替裁决的核心保持项）：**防重入**——框架 acquire 对同 owner 未过期
//! 重入会重新授予（SQL `owner = excluded.owner` 分支），桥接层必须保持"重入即
//! 拒绝"（调用方归 4002 会话冲突的前提）。其余契约：互斥、释放重取 generation
//! 单调、释放后旧凭据 renew/release 不复活、is_held 映射、并发同 owner 单赢家。
use std::sync::Arc;
use std::time::Duration;

use adk_core::LeaseStore as _;
use adk_session::SqliteLeaseStore;
use agent::{SessionLease, StoreSessionLease};
use uuid::Uuid;

/// SQLite 真库夹具：临时文件库 + SqliteLeaseStore（独立 sqlx 池）+ migrate 建表，
/// 返回（桥接实例，框架原生 store——语义差异锚定用）。
async fn sqlite_bridge() -> (Arc<dyn SessionLease>, Arc<SqliteLeaseStore>) {
    let file = std::env::temp_dir().join(format!("adk-lease-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导
    // 绝对路径（db-core test_sqlite 同款口径）
    let path = file.to_string_lossy().replace('\\', "/");
    let url = format!("sqlite:///{path}?mode=rwc");
    let store = SqliteLeaseStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("lease store 连接失败：{}", e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("lease store 迁移失败：{}", e.message));
    let store = Arc::new(store);
    (
        Arc::new(StoreSessionLease::new(
            store.clone() as Arc<dyn adk_core::LeaseStore>
        )),
        store,
    )
}

/// 哨兵语义：同 owner 未过期重入必须返回 None。先锚定框架原生语义确实会重授予
///（防重入门的必要性事实），再断言桥接层挡下（solo 单机同 owner 重入即并发异常，
/// 保守拒绝）。
#[tokio::test]
async fn same_owner_reentry_is_rejected() {
    let (bridge, framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let first = bridge
        .acquire(session, owner, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"));
    assert!(first.is_some(), "空闲会话首次 acquire 成功");
    // 事实锚定：绕过桥接直接调框架 store——同 owner 重入被框架重新授予（epoch+1）
    let raw = framework
        .acquire(
            &StoreSessionLease::key(session),
            &owner.to_string(),
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("框架 acquire 失败：{}", e.message));
    assert!(
        raw.is_some(),
        "框架原生语义对同 owner 重入会重新授予（直替语义差异的事实前提）"
    );
    // 哨兵：桥接层同 owner 未过期重入必须 None
    let reentry = bridge
        .acquire(session, owner, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"));
    assert!(
        reentry.is_none(),
        "同 owner 未过期重入必须返回 None（防重入守卫）"
    );
}

/// 互斥：owner-a 持有期 owner-b acquire → None（调用方归 4002 会话冲突，不回归）。
#[tokio::test]
async fn second_owner_conflicts_while_held() {
    let (bridge, _framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    let first = bridge
        .acquire(session, Uuid::now_v7(), Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"));
    assert!(first.is_some(), "空闲会话首次 acquire 成功");
    let second = bridge
        .acquire(session, Uuid::now_v7(), Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"));
    assert!(
        second.is_none(),
        "他人持有期 acquire 必须 None（→ 4002 路径）"
    );
}

/// 释放后重取：release 后新 owner acquire 成功且 generation 单调递增（fencing
/// token 不回退——旧持有者凭据在消费端校验时必然失配）。
#[tokio::test]
async fn reacquire_after_release_monotonic_generation() {
    let (bridge, _framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    let owner_a = Uuid::now_v7();
    let owner_b = Uuid::now_v7();
    let g1 = bridge
        .acquire(session, owner_a, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"))
        .unwrap_or_else(|| panic!("空闲会话 acquire 成功"));
    bridge
        .release(g1.clone())
        .await
        .unwrap_or_else(|e| panic!("release 失败：{e}"));
    let g2 = bridge
        .acquire(session, owner_b, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"))
        .unwrap_or_else(|| panic!("释放后新 owner acquire 必须成功"));
    assert_ne!(g2.owner, g1.owner, "释放后由新 owner 持有");
    assert!(
        g2.generation > g1.generation,
        "generation 单调递增（框架 epoch fencing 不回退）：{} → {}",
        g1.generation,
        g2.generation
    );
}

/// 释放后续期拒绝：release 后旧凭据 renew 恒拒（框架 released 列语义——续期不得
/// 复活已释放租约）；旧凭据 release 幂等 no-op 不复活租约；is_held 恒 false。
#[tokio::test]
async fn stale_credentials_after_release_cannot_revive() {
    let (bridge, framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let guard = bridge
        .acquire(session, owner, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"))
        .unwrap_or_else(|| panic!("空闲会话 acquire 成功"));
    bridge
        .release(guard.clone())
        .await
        .unwrap_or_else(|e| panic!("release 失败：{e}"));
    // 旧凭据拼框架 Lease 直调 renew：released 行过滤恒失配 → stale_epoch 错误
    let stale = adk_core::lease::Lease {
        resource: StoreSessionLease::key(session),
        owner: owner.to_string(),
        epoch: guard.generation as u64,
        expires_at: chrono::Utc::now(),
    };
    let renewed = framework.renew(&stale, Duration::from_secs(120)).await;
    assert!(
        renewed.is_err(),
        "释放后同凭据 renew 必须被框架拒绝（released 行不复活）"
    );
    // 旧凭据再 release：幂等 no-op（released 已 TRUE，二次 UPDATE 无变化），
    // 不复活租约
    bridge
        .release(guard)
        .await
        .unwrap_or_else(|e| panic!("幂等 release 失败：{e}"));
    assert!(!bridge.is_held(session).await, "释放后 is_held 恒 false");
}

/// is_held 映射（桥接经框架 current 实现）：无租约 false / 持有期 true / 释放后 false。
#[tokio::test]
async fn is_held_maps_current() {
    let (bridge, _framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    assert!(!bridge.is_held(session).await, "无租约 is_held = false");
    let guard = bridge
        .acquire(session, Uuid::now_v7(), Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("acquire 失败：{e}"))
        .unwrap_or_else(|| panic!("空闲会话 acquire 成功"));
    assert!(bridge.is_held(session).await, "持有期 is_held = true");
    bridge
        .release(guard)
        .await
        .unwrap_or_else(|e| panic!("release 失败：{e}"));
    assert!(!bridge.is_held(session).await, "释放后 is_held = false");
}

/// 并发同 owner 双 acquire 恰好一胜：防重入三段组合在无锁下存在双胜窗口，
/// 桥接进程内串行门闩收口——第二个进入临界区时 current 门必命中。
#[tokio::test]
async fn concurrent_same_owner_acquire_single_winner() {
    let (bridge, _framework) = sqlite_bridge().await;
    let session = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let (r1, r2) = tokio::join!(
        bridge.acquire(session, owner, Duration::from_secs(60)),
        bridge.acquire(session, owner, Duration::from_secs(60)),
    );
    let (r1, r2) = (
        r1.unwrap_or_else(|e| panic!("acquire 失败：{e}")),
        r2.unwrap_or_else(|e| panic!("acquire 失败：{e}")),
    );
    let wins = usize::from(r1.is_some()) + usize::from(r2.is_some());
    assert_eq!(
        wins, 1,
        "并发同 owner 双 acquire 必须恰好一胜（防重入 + 串行门闩）"
    );
}
