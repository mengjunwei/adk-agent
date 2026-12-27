#![cfg(feature = "redis")]

//! 降级矩阵测试（设计 §5.6 fail-open）：mock 故障注入 + 内存后端语义对齐，
//! 离线恒跑（Global Constraints：测试禁真实 Redis）。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use util::AppResult;

use kv_core::redis::{CacheWithFallback, HealthCheck, KvHealthProbe, LoadFn};

/// 恒失败的缓存后端（模拟 kv-redis 断连）。
struct FailingCache;

#[async_trait::async_trait]
impl kv_core::Cache<String, Vec<u8>> for FailingCache {
    async fn get(&self, _key: &String) -> AppResult<Option<Vec<u8>>> {
        Err(util::AppError::Upstream("kv 断连".into()))
    }
    async fn set_with_ttl(&self, _key: String, _value: Vec<u8>, _ttl: Duration) -> AppResult<()> {
        Err(util::AppError::Upstream("kv 断连".into()))
    }
}

/// 正常缓存（命中计数）。
struct CountingCache {
    hits: AtomicUsize,
}

#[async_trait::async_trait]
impl kv_core::Cache<String, Vec<u8>> for CountingCache {
    async fn get(&self, _key: &String) -> AppResult<Option<Vec<u8>>> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(Some(b"from-cache".to_vec()))
    }
    async fn set_with_ttl(&self, _key: String, _value: Vec<u8>, _ttl: Duration) -> AppResult<()> {
        Ok(())
    }
}

fn loader(counter: &Arc<AtomicUsize>) -> LoadFn {
    let c = Arc::clone(counter);
    Arc::new(move |_key: String| {
        let c = Arc::clone(&c);
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Some(b"from-db".to_vec()))
        }) as BoxFuture<'static, AppResult<Option<Vec<u8>>>>
    })
}

fn probe_with(flag: Arc<AtomicBool>, interval: Duration) -> Arc<KvHealthProbe> {
    let check: HealthCheck = Arc::new(move || {
        let f = Arc::clone(&flag);
        Box::pin(async move { f.load(Ordering::SeqCst) }) as BoxFuture<'static, bool>
    });
    KvHealthProbe::spawn(check, interval)
}

#[tokio::test]
async fn cache_failure_falls_open_to_db() {
    let flag = Arc::new(AtomicBool::new(true));
    let probe = probe_with(Arc::clone(&flag), Duration::from_secs(3600)); // 探测周期足够长：不干扰
    let db_hits = Arc::new(AtomicUsize::new(0));
    let fb = CacheWithFallback::new(
        Arc::new(FailingCache) as Arc<dyn kv_core::Cache<String, Vec<u8>>>,
        loader(&db_hits),
        probe,
    );
    let got = fb.get("authz:user:1").await.unwrap_or_default();
    assert_eq!(
        got,
        Some(b"from-db".to_vec()),
        "kv 故障时必须 fail-open 直查 DB"
    );
    assert_eq!(db_hits.load(Ordering::SeqCst), 1);
    assert!(fb.is_degraded(), "首次故障后进入降级态");
    // 降级窗口内的后续读取不再打缓存（也直查 DB）
    let got2 = fb.get("authz:user:1").await.unwrap_or_default();
    assert_eq!(got2, Some(b"from-db".to_vec()));
    assert_eq!(db_hits.load(Ordering::SeqCst), 2);
    // 降级窗口 set 静默成功（不报错、不升级故障）
    assert!(
        fb.set_with_ttl("k".into(), b"v".to_vec(), Duration::from_secs(60))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn recovered_cache_serves_again() {
    let flag = Arc::new(AtomicBool::new(true));
    // 快探测周期：标志翻转后探测会自动恢复 healthy
    let probe = probe_with(Arc::clone(&flag), Duration::from_millis(10));
    let db_hits = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(CountingCache {
        hits: AtomicUsize::new(0),
    });
    let fb = CacheWithFallback::new(
        Arc::clone(&cache) as Arc<dyn kv_core::Cache<String, Vec<u8>>>,
        loader(&db_hits),
        Arc::clone(&probe),
    );
    // 健康时：走缓存
    let got = fb.get("k").await.unwrap_or_default();
    assert_eq!(got, Some(b"from-cache".to_vec()));
    assert_eq!(db_hits.load(Ordering::SeqCst), 0);
    // 故障 → 降级 → DB
    flag.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!probe.healthy());
    let got2 = fb.get("k").await.unwrap_or_default();
    assert_eq!(got2, Some(b"from-db".to_vec()));
    // 恢复 → 探测翻回 healthy → 回缓存
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(probe.healthy());
    let got3 = fb.get("k").await.unwrap_or_default();
    assert_eq!(got3, Some(b"from-cache".to_vec()), "恢复后必须回缓存路径");
    assert_eq!(cache.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn probe_flips_health_periodically() {
    let flag = Arc::new(AtomicBool::new(false));
    let probe = probe_with(Arc::clone(&flag), Duration::from_millis(5));
    // spawn 初始视为健康；等首次探测（interval 首 tick 立即）落地后再断言失败态
    // （偏差：brief 原样 spawn 后立即断言，current_thread 调度下后台任务必未运行，必挂）
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!probe.healthy(), "初始探测失败应为不健康");
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(probe.healthy(), "探测成功后必须翻转为健康");
}
