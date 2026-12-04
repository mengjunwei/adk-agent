//! 内存 kv 后端（moka + tokio broadcast）：solo / 测试形态（设计 §1.3 profile 表）。
//! 边界（设计 §3.3）：进程内可见——跨节点不可见；互斥一律走 lease，本 crate 无锁语义。
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{Mutex, RwLock, broadcast};
use tokio_stream::StreamExt as _;
use util::AppResult;

use kv_core::{Cache, Message, PubSub, Queue, Subscription};

/// 携带逐条 TTL 的值包装：per-entry 过期信息随值入缓存，Expiry 回调据此判定。
#[derive(Debug, Clone)]
struct TtlValue<V> {
    value: V,
    ttl: Duration,
}

/// moka per-entry 过期策略：create/update 均返回条目自身 TTL（覆盖写重置 TTL）。
struct PerEntryExpiry;

impl<K, V> moka::Expiry<K, TtlValue<V>> for PerEntryExpiry {
    fn expire_after_create(
        &self,
        _key: &K,
        value: &TtlValue<V>,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(value.ttl)
    }

    fn expire_after_update(
        &self,
        _key: &K,
        value: &TtlValue<V>,
        _updated_at: Instant,
        _duration_until_expiry: Option<Duration>,
    ) -> Option<Duration> {
        Some(value.ttl)
    }
}

/// moka 内存缓存（Caffeine 风格并发缓存，per-entry TTL；进程内可见——solo/测试后端，跨节点不可见）。
pub struct MemoryCache<K, V> {
    inner: moka::future::Cache<K, TtlValue<V>>,
}

impl<K, V> MemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + Clone + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub fn new(capacity: u64) -> Self {
        Self {
            inner: moka::future::Cache::builder()
                .max_capacity(capacity)
                .expire_after(PerEntryExpiry)
                .build(),
        }
    }
}

#[async_trait]
impl<K, V> Cache<K, V> for MemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + Clone + 'static,
    V: Clone + Send + Sync + 'static,
{
    async fn get(&self, key: &K) -> AppResult<Option<V>> {
        // moka 读路径惰性判定过期：过期条目不返回
        Ok(self.inner.get(key).await.map(|v| v.value))
    }

    async fn set_with_ttl(&self, key: K, value: V, ttl: Duration) -> AppResult<()> {
        // 覆盖写经 expire_after_update 重置为新 TTL（authz 短 TTL 缓存依赖逐条独立 TTL）
        self.inner.insert(key, TtlValue { value, ttl }).await;
        Ok(())
    }
}

/// 进程内发布订阅（tokio broadcast per channel；lagged 订阅者丢弃滞后消息；
/// 进程内可见——solo/测试后端，跨节点不可见）。
pub struct MemoryPubSub {
    channels: RwLock<HashMap<String, broadcast::Sender<Message>>>,
    capacity: usize,
}

impl MemoryPubSub {
    pub fn new(capacity: usize) -> Self {
        Self {
            channels: RwLock::new(HashMap::new()),
            capacity,
        }
    }
}

#[async_trait]
impl PubSub for MemoryPubSub {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()> {
        let guard = self.channels.read().await;
        if let Some(tx) = guard.get(channel) {
            // Redis 语义：无接收者（含全部 lagged 关闭）时静默成功
            let msg = Message {
                channel: channel.to_string(),
                payload: Bytes::copy_from_slice(payload),
            };
            let _ = tx.send(msg);
        }
        Ok(())
    }

    async fn subscribe(&self, channel: &str) -> AppResult<Subscription> {
        let mut guard = self.channels.write().await;
        let tx = guard
            .entry(channel.to_string())
            .or_insert_with(|| broadcast::channel(self.capacity).0);
        let rx = tx.subscribe();
        // BroadcastStream：lagged（落后超容量）产出 Err——过滤为跳过，保序尽力
        let stream = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(|item| item.ok());
        Ok(Box::pin(stream))
    }
}

/// 进程内 FIFO 队列（V1 无消费者；二期 scheduler 域接入；
/// 进程内可见——solo/测试后端，跨节点不可见）。
pub struct MemoryQueue<V> {
    inner: Mutex<HashMap<String, VecDeque<V>>>,
}

impl<V> MemoryQueue<V> {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }
}

impl<V> Default for MemoryQueue<V> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<V> Queue<V> for MemoryQueue<V>
where
    V: Send + Sync + 'static,
{
    async fn enqueue(&self, topic: &str, value: V) -> AppResult<()> {
        let mut guard = self.inner.lock().await;
        guard.entry(topic.to_string()).or_default().push_back(value);
        Ok(())
    }

    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>> {
        let mut guard = self.inner.lock().await;
        let Some(queue) = guard.get_mut(topic) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(max.min(queue.len()));
        while out.len() < max {
            match queue.pop_front() {
                Some(v) => out.push(v),
                None => break,
            }
        }
        Ok(out)
    }
}
