//! RESP 家族 kv 后端（Redis / Valkey / Dragonfly 共用 redis-rs；设计 §3.3）。
//! 启动能力探测：PING + STREAMS 实测 → BackendDescriptor 写入节点 capabilities；
//! Garnet 等无 STREAMS 的部署在探测期禁用队列路径（队列能力位仅作观测）。
//! Queue 为无消费者预留（D9）：V1 零消费路径；二期任务编排走 adk-rust 内置
//! DurableRunStore/ScheduleStore（adk-session 自带 redis 后端），不消费 kv-core::Queue。
pub mod backend;
pub mod fallback;
pub mod probe;

pub use backend::{KvRedis, RedisCache, RedisPubSub, RedisQueue, parse_xread_group, stream_key};
pub use fallback::{CacheWithFallback, HealthCheck, KvHealthProbe, LoadFn, PubSubWithFallback};
pub use probe::{descriptor_from_probes, parse_server_kind, probe_backend};

/// 测试支撑再导出（feature "test-support"）。
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::fallback::static_probe;
}
