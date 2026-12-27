//! 缓存抽象层：Cache / PubSub / Queue 三 trait + 能力矩阵（设计 §1.2、§3.3）。
//! 纪律：**互斥不在此层**——一律走 lease（DB CAS + generation fencing），消除
//! 双轨；kv-core 不提供 Lock trait。
//! trait 只允许使用 RESP 家族共同能力子集；Queue 为无消费者预留（D9：二期编排
//! 走 adk-rust ScheduleStore 不经过本 trait，实现保留供可选场景——设计 §0.2 队列行）。
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use util::AppResult;

/// memory 后端模块（原 kv-memory；item 160 期 2 并入——moka 内存后端，
/// solo/测试形态，跨节点不可见；feature "memory" 默认开）。
#[cfg(feature = "memory")]
pub mod memory;

/// redis 后端模块（原 kv-redis crate，item 160 期 5 并入）：RESP 家族
/// （Redis/Valkey/Dragonfly 共用 redis-rs）+ 降级回退；feature "redis" 不进
/// default——cluster 装配链经 server-core/cluster → kv-core/redis 开启。
#[cfg(feature = "redis")]
pub mod redis;

/// 后端能力枚举（设计 §3.3 矩阵列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    Cache,
    PubSub,
    /// 队列能力（RESP 家族经 STREAMS 实现——Redis/Valkey/Dragonfly 有、Garnet 无；
    /// memory 后端为进程内实现）
    Queue,
    Streams,
}

/// 后端能力描述：启动探测后写入节点 capabilities（cluster gossip 载荷）。
/// 本实现的 `detect` 是静态基线矩阵；redis 后端模块的运行期版本探测覆盖之
/// （如 Dragonfly STREAMS 版本验证）。
#[derive(Debug, Clone)]
pub struct BackendDescriptor {
    pub backend: String,
    pub capabilities: Vec<Capability>,
}

impl BackendDescriptor {
    pub fn detect(backend: &str) -> Self {
        use Capability::*;
        let capabilities = match backend {
            "redis" | "valkey" | "dragonfly" => vec![Cache, PubSub, Queue, Streams],
            "garnet" => vec![Cache, PubSub], // 无 STREAMS：队列依赖路径禁用
            "memory" => vec![Cache, PubSub, Queue], // 进程内（solo/测试；跨节点不可见）
            _ => Vec::new(),
        };
        Self {
            backend: backend.to_string(),
            capabilities,
        }
    }

    pub fn has(&self, c: Capability) -> bool {
        self.capabilities.contains(&c)
    }
}

/// 键值缓存（authz 判定短 TTL 缓存 / 会话配置缓存的抽象底座）。
#[async_trait]
pub trait Cache<K, V>: Send + Sync {
    async fn get(&self, key: &K) -> AppResult<Option<V>>;
    async fn set_with_ttl(&self, key: K, value: V, ttl: Duration) -> AppResult<()>;
}

/// PubSub 消息（bus 在 payload 上叠加 W3C trace context，编解码由 telemetry 提供）。
#[derive(Debug, Clone)]
pub struct Message {
    pub channel: String,
    pub payload: Bytes,
}

/// 订阅句柄：跨后端统一的消息流（memory 广播 / redis 订阅均归一到此形态）。
pub type Subscription = Pin<Box<dyn tokio_stream::Stream<Item = Message> + Send>>;

/// 发布订阅（bus 只依赖本 trait——Garnet 的 PubSub 受支持，bus 不受影响，设计 §3.3）。
#[async_trait]
pub trait PubSub: Send + Sync {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()>;
    async fn subscribe(&self, channel: &str) -> AppResult<Subscription>;
}

/// FIFO 队列（无消费者预留，D9）：V1 零消费者；二期任务编排走 adk-rust 内置
/// DurableRunStore/ScheduleStore，不消费本 trait——通用数据面预留。
#[async_trait]
pub trait Queue<V>: Send + Sync {
    async fn enqueue(&self, topic: &str, value: V) -> AppResult<()>;
    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<V>>;
}
