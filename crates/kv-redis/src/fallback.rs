//! kv 层 fail-open 降级（设计 §5.6 降级矩阵）：
//! - 检测：KvHealthProbe 周期后台探测（Cache trait 一次 set_with_ttl+get 往返）+ 命令级错误即时翻转；
//! - 行为：缓存 miss/故障 → 直查 DB（loader）；降级窗口 set 静默丢弃；
//! - 边界：**缓存层故障绝不升级为全站不可用**（DB 才是事实源，fail-closed 只适用于 DB 故障）。
//!   租约心跳暂停窗口内继续信任现有持有者（fencing 保安全）——
//!   lease 侧语义，不在本模块。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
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

// ---------------------------------------------------------------------------
// PubSub 降级（返工对照 WSL 集成测试发现 #7 / L6 Redis 停机窗）：Redis 停机窗内
// `bus.subscribe_session` 无降级路径（6001 上游错误直透 POST /run）→ run 域整体
// 不可用——§5.6「缓存层故障绝不升级为全站不可用」的 PubSub 面。CacheWithFallback
// 同族语义：远端 Redis 优先、故障即降级进程内兜底，恢复自动回归远端；订阅面
// 永不失败（执行面 POST /run 前置订阅不再被 Redis 抖动打死）。
//
// 双源投递形态（无载荷侵入——不包信封不改 payload 字节）：
// - 订阅 = 本地枢纽直通流 + 远端监督流（断线指数退避重连）汇入同一下行通道；
// - 发布 = 远端优先；**远端失败才落本地枢纽**（健康窗远端 echo 回环是唯一
//   投递路径，本地直投只在降级窗发生——单事件恰一次送达，无去重需求）。
// - 降级窗语义：本节点订阅者照常收发（本地枢纽）；跨节点直播降级（对端经
//   transcript 回放追平）；恢复窗短暂双活时跨源乱序可能（SSE 事件流为 UI
//   增量面，回放侧一致性由 transcript 行序承载——登记为接受的降级语义）。
// ---------------------------------------------------------------------------

const PUBSUB_RECONNECT_MIN: std::time::Duration = std::time::Duration::from_millis(500);
const PUBSUB_RECONNECT_MAX: std::time::Duration = std::time::Duration::from_secs(10);

/// 远端优先、故障降级进程内的 PubSub 装饰器（CacheWithFallback 的 PubSub 面）。
/// `local` 为进程内枢纽（kv-memory::MemoryPubSub——solo 同源实现），装配处传入。
pub struct PubSubWithFallback {
    remote: Arc<dyn kv_core::PubSub>,
    local: Arc<dyn kv_core::PubSub>,
    /// 降级标志（近端语义：true = 远端最近一次发布失败——告警与恢复回执的翻转锚）
    degraded: AtomicBool,
}

impl PubSubWithFallback {
    pub fn new(remote: Arc<dyn kv_core::PubSub>, local: Arc<dyn kv_core::PubSub>) -> Self {
        Self {
            remote,
            local,
            degraded: AtomicBool::new(false),
        }
    }

    /// 观测面：远端是否处于降级窗（诊断/测试锚；不参与判定）。
    pub fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }
}

#[async_trait::async_trait]
impl kv_core::PubSub for PubSubWithFallback {
    /// 订阅：本地枢纽直通 + 远端监督重连汇流——**永不失败**（执行面前置订阅
    /// 的可用性锚；远端缺席只降级跨节点转发，不升级为调用方错误）。
    async fn subscribe(&self, channel: &str) -> AppResult<kv_core::Subscription> {
        let local_rx = self.local.subscribe(channel).await?;
        let (tx, rx) = tokio::sync::mpsc::channel::<kv_core::Message>(256);
        // 本地枢纽转发（降级窗投递路径）：rx 关闭即退（closed() 竞争安全）
        let tx_local = tx.clone();
        tokio::spawn(async move {
            let mut local_rx = std::pin::pin!(local_rx);
            loop {
                tokio::select! {
                    m = local_rx.next() => {
                        let Some(m) = m else { break };
                        if tx_local.send(m).await.is_err() { break; }
                    }
                    _ = tx_local.closed() => break,
                }
            }
        });
        // 远端监督：订阅成功即流转发；断流/失败按指数退避重连（500ms 起 10s 封顶）
        // ——健康窗远端 echo 回环（本节点发布 → Redis → 本订阅），降级恢复后
        // 自动回归远端路径，无需重新订阅。
        let remote = Arc::clone(&self.remote);
        let channel = channel.to_string();
        let degraded = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            let tx_remote = tx;
            let mut backoff = PUBSUB_RECONNECT_MIN;
            loop {
                if tx_remote.is_closed() {
                    return; // 订阅方已释放（监督生命周期 = 订阅生命周期）
                }
                match remote.subscribe(&channel).await {
                    Ok(sub) => {
                        backoff = PUBSUB_RECONNECT_MIN;
                        let mut sub = std::pin::pin!(sub);
                        loop {
                            tokio::select! {
                                m = sub.next() => {
                                    match m {
                                        Some(m) => {
                                            if tx_remote.send(m).await.is_err() { return; }
                                        }
                                        None => break, // 远端连接断（Redis 停机/重启）
                                    }
                                }
                                _ = tx_remote.closed() => return,
                            }
                        }
                    }
                    Err(e) => {
                        // 每次连接失败的 warn 收敛为降级沿（监督任务内共享标志——
                        // 重连风暴窗口单条日志，恢复不另行 info——发布面有恢复回执）
                        if !degraded.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                error = %e,
                                channel = %channel,
                                "bus 远端订阅失败，进入进程内降级（持续重连）"
                            );
                        }
                    }
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(PUBSUB_RECONNECT_MAX);
            }
        });
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }

    /// 发布：远端优先；失败降级本地枢纽（不升级为调用方错误——CacheWithFallback
    /// set_with_ttl 同款口径）。健康窗远端 echo 回环投递给本节点订阅者；降级窗
    /// 本地直投（跨节点转发缺席——transcript 回放兜底）。
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()> {
        match self.remote.publish(channel, payload).await {
            Ok(()) => {
                // 降级沿恢复回执（下一发布即回远端主路径）
                if self.degraded.swap(false, Ordering::Relaxed) {
                    tracing::info!(channel, "bus 远端发布恢复（退出进程内降级）");
                }
                Ok(())
            }
            Err(e) => {
                if !self.degraded.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        error = %e,
                        channel,
                        "bus 远端发布失败，降级进程内投递（跨节点转发缺席）"
                    );
                }
                self.local.publish(channel, payload).await
            }
        }
    }
}

#[cfg(test)]
mod fallback_pubsub_tests {
    use super::*;
    use futures::StreamExt;
    use kv_core::PubSub as _;
    use kv_core::memory::MemoryPubSub;
    use std::sync::Mutex;
    use util::AppError;

    /// 可翻转远端桩：healthy=false 恒 Err；healthy=true 记录发布的频道并回 Ok
    /// （subscribe 恒 Err——远端订阅重连由监督循环承担，桩面只验证发布路由）。
    struct SwitchableRemote {
        healthy: AtomicBool,
        published: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl kv_core::PubSub for SwitchableRemote {
        async fn publish(&self, channel: &str, _payload: &[u8]) -> AppResult<()> {
            if self.healthy.load(Ordering::Relaxed) {
                if let Ok(mut g) = self.published.lock() {
                    g.push(channel.to_string());
                }
                Ok(())
            } else {
                Err(AppError::Upstream("redis down（桩）".into()))
            }
        }

        async fn subscribe(&self, _channel: &str) -> AppResult<kv_core::Subscription> {
            Err(AppError::Upstream("redis down（桩）".into()))
        }
    }

    fn remote(healthy: bool) -> Arc<SwitchableRemote> {
        Arc::new(SwitchableRemote {
            healthy: AtomicBool::new(healthy),
            published: Mutex::new(Vec::new()),
        })
    }

    /// 订阅永不失败（发现 #7 主锚）：远端恒 Err 之下 subscribe 返回 Ok，
    /// 降级发布经本地枢纽抵达订阅者——Redis 停机窗 run 域可用的语义锁。
    #[tokio::test]
    async fn subscribe_never_fails_and_local_fallback_delivers() {
        let r = remote(false);
        let ps = PubSubWithFallback::new(
            r.clone() as Arc<dyn kv_core::PubSub>,
            Arc::new(MemoryPubSub::new(64)),
        );
        let mut sub = ps
            .subscribe("session:fb-1")
            .await
            .unwrap_or_else(|e| panic!("订阅不得失败: {e}"));
        // 远端失败 → 本地兜底投递
        ps.publish("session:fb-1", br#"{"event":1}"#)
            .await
            .unwrap_or_else(|e| panic!("降级发布不得失败: {e}"));
        assert!(ps.is_degraded(), "发布失败进入降级沿");
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
            .await
            .unwrap_or_else(|_: tokio::time::error::Elapsed| panic!("等待本地投递超时"));
        assert!(msg.is_some(), "降级窗本地枢纽投递抵达订阅者");
        assert_eq!(
            msg.as_ref().map(|m| m.channel.as_str()),
            Some("session:fb-1")
        );
        assert!(
            r.published.lock().map(|g| g.is_empty()).unwrap_or_default(),
            "远端失败窗发布不得记为远端投递"
        );
    }

    /// 恢复回执：远端回归后发布路由回远端（降级沿翻转），本地枢纽静默。
    #[tokio::test]
    async fn publish_routes_back_to_remote_after_recovery() {
        let r = remote(false);
        let ps = PubSubWithFallback::new(
            r.clone() as Arc<dyn kv_core::PubSub>,
            Arc::new(MemoryPubSub::new(64)),
        );
        let mut sub = ps
            .subscribe("session:fb-2")
            .await
            .unwrap_or_else(|e| panic!("订阅不得失败: {e}"));
        ps.publish("session:fb-2", b"degraded")
            .await
            .unwrap_or_else(|e| panic!("降级发布不得失败: {e}"));
        assert!(ps.is_degraded());
        // 排空降级窗消息（聚焦恢复窗的本地静默断言）
        let degraded_msg = tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
            .await
            .unwrap_or_else(|_: tokio::time::error::Elapsed| panic!("等待降级窗投递超时"));
        assert_eq!(
            degraded_msg.as_ref().map(|m| m.payload.as_ref()),
            Some(b"degraded".as_slice()),
            "降级窗本地枢纽投递抵达订阅者"
        );
        // 远端恢复
        r.healthy.store(true, Ordering::Relaxed);
        ps.publish("session:fb-2", b"recovered")
            .await
            .unwrap_or_else(|e| panic!("恢复发布不得失败: {e}"));
        assert!(!ps.is_degraded(), "恢复沿翻回远端主路径");
        assert_eq!(
            r.published.lock().map(|g| g.len()).unwrap_or_default(),
            1,
            "恢复后发布记为远端投递"
        );
        // 本地枢纽不应再收到（远端健康窗无本地直投——无 echo 双投）
        let drained = tokio::time::timeout(std::time::Duration::from_millis(200), sub.next()).await;
        assert!(
            drained.is_err(),
            "健康窗本地枢纽不得收到直投（echo 回环是唯一投递路径）"
        );
    }

    /// 远端流转发（健康窗主路径）：远端订阅成功时其消息汇入同一下行通道。
    #[tokio::test]
    async fn remote_stream_merges_into_subscription() {
        // 健康远端桩：subscribe 返回一条固定消息的流
        struct HealthyRemote;
        #[async_trait::async_trait]
        impl kv_core::PubSub for HealthyRemote {
            async fn publish(&self, _c: &str, _p: &[u8]) -> AppResult<()> {
                Err(AppError::Upstream("unreachable".into()))
            }
            async fn subscribe(&self, channel: &str) -> AppResult<kv_core::Subscription> {
                let (tx, rx) = tokio::sync::mpsc::channel(4);
                let msg = kv_core::Message {
                    channel: channel.to_string(),
                    payload: bytes::Bytes::from_static(b"from-remote"),
                };
                tokio::spawn(async move {
                    tx.send(msg).await.ok();
                });
                Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
            }
        }
        let ps = PubSubWithFallback::new(Arc::new(HealthyRemote), Arc::new(MemoryPubSub::new(64)));
        let mut sub = ps
            .subscribe("session:fb-3")
            .await
            .unwrap_or_else(|e| panic!("订阅不得失败: {e}"));
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
            .await
            .unwrap_or_else(|_: tokio::time::error::Elapsed| panic!("等待远端流超时"));
        assert_eq!(
            msg.as_ref().map(|m| m.payload.as_ref()),
            Some(b"from-remote".as_slice()),
            "远端流经监督汇入同一下行通道（健康窗主路径）"
        );
    }
}
