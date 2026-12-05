//! kv 层 fail-open 降级（设计 §5.6 降级矩阵）：
//! - 检测：KvHealthProbe 周期后台探测（Cache trait 一次 set_with_ttl+get 往返）+ 命令级错误即时翻转；
//! - 行为：缓存 miss/故障 → 直查 DB（loader）；降级窗口 set 静默丢弃；
//! - 边界：**缓存层故障绝不升级为全站不可用**（DB 才是事实源，fail-closed 只适用于 DB 故障）。
//!   租约心跳暂停窗口内继续信任现有持有者（fencing 保安全）——
//!   lease 侧语义，不在本模块。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use util::AppResult;

/// fail-open 直查 DB 的加载器（装配处闭包包装具体 Repository 查询）。
pub type LoadFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, AppResult<Option<Vec<u8>>>> + Send + Sync>;

/// 健康检查函数（装配处用局部 probe_kv 包装：Cache trait 一次 set_with_ttl+get 往返，见 Task 11）。
pub type HealthCheck = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// kv 后端健康探针：周期后台探测并翻转子（307 降级判定与 fail-open 共用）。
pub struct KvHealthProbe {
    healthy: Arc<AtomicBool>,
}

impl KvHealthProbe {
    /// 启动周期探测任务并返回探针句柄（初始视为健康，首个周期后反映探测结果）。
    pub fn spawn(check: HealthCheck, interval: Duration) -> Arc<Self> {
        let healthy = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&healthy);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let ok = check().await;
                flag.store(ok, Ordering::Relaxed);
            }
        });
        Arc::new(Self { healthy })
    }

    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    /// 共享降级标志（CacheWithFallback 构造用）。
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.healthy)
    }
}

/// Cache 装饰器（计划 2 签名 Cache<String, Vec<u8>>）：故障 fail-open 直查 DB、恢复自动回缓存。
/// 与 KvHealthProbe 共享同一健康标志（true=健康 / false=降级）：周期探测按探测结果覆盖，
/// 命令级错误即时写 false 进入降级——恢复由下一个探测周期翻回 true 自动回缓存路径。
pub struct CacheWithFallback {
    cache: Arc<dyn kv_core::Cache<String, Vec<u8>>>,
    loader: LoadFn,
    healthy: Arc<AtomicBool>,
}

impl CacheWithFallback {
    pub fn new(
        cache: Arc<dyn kv_core::Cache<String, Vec<u8>>>,
        loader: LoadFn,
        probe: Arc<KvHealthProbe>,
    ) -> Self {
        Self {
            cache,
            loader,
            healthy: probe.flag(),
        }
    }

    /// 读取：降级窗口直查 DB；健康走缓存；缓存报错即时进入降级并直查（本请求不失败）。
    pub async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        if !self.healthy.load(Ordering::Relaxed) {
            return (self.loader)(key.to_string()).await;
        }
        match self.cache.get(&key.to_string()).await {
            Ok(v) => Ok(v),
            Err(e) => {
                self.healthy.store(false, Ordering::Relaxed);
                tracing::warn!(error = %e, key, "kv 缓存不可用，降级直查 DB（fail-open）");
                (self.loader)(key.to_string()).await
            }
        }
    }

    /// 写入：降级窗口静默成功（不报错不升级）；健康走缓存（写失败进入降级态但返回 Ok）。
    pub async fn set_with_ttl(&self, key: String, value: Vec<u8>, ttl: Duration) -> AppResult<()> {
        if !self.healthy.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Err(e) = self.cache.set_with_ttl(key.clone(), value, ttl).await {
            self.healthy.store(false, Ordering::Relaxed);
            tracing::warn!(error = %e, key, "kv 缓存写失败，进入降级（不阻塞调用方）");
        }
        Ok(())
    }

    pub fn is_degraded(&self) -> bool {
        !self.healthy.load(Ordering::Relaxed)
    }
}

/// 测试支撑：构造固定健康态的探针（不启动后台任务；feature "test-support"）。
#[cfg(feature = "test-support")]
pub fn static_probe(healthy: bool) -> std::sync::Arc<KvHealthProbe> {
    std::sync::Arc::new(KvHealthProbe {
        healthy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(healthy)),
    })
}
