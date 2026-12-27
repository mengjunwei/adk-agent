//! RESP 家族三 trait 实现：Cache（GET/SET+TTL/DEL）、PubSub（PUBLISH/SUBSCRIBE→mpsc）、
//! Queue（XADD/XREADGROUP/XACK，消费组幂等创建）。
//! 互斥一律走 lease（kv 层不提供 Lock，设计 §3.1 锁正确性），本模块只做数据面。
//!
//! redis-rs 1.8 API 事实（已核对本地源码）：RESP2 嵌套响应解析为 `Value::Array`
//! （`Value::Bulk` 已移除）；`PubSub::into_on_message` 消费连接返回自有消息流
//! （spawn 桥接场景专用）。
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use util::{AppError, AppResult};

/// 统一的 kv 后端错误出口（6000 段上游网络错误）。
fn kv_err(e: ::redis::RedisError) -> AppError {
    AppError::Upstream(format!("kv 后端错误：{e}"))
}

/// 队列 STREAM 键规范（与 Cache 键空间隔离）。
pub fn stream_key(topic: &str) -> String {
    format!("adk:queue:{topic}")
}

/// XREADGROUP 响应解析：[[stream-key, [[entry-id, [[field, value], ...]], ...]]] → 取字段 "d" 的载荷。
/// 协议事实（Redis XREADGROUP 响应文档）：entry 的字段段为**扁平交替数组**
/// [f1, v1, f2, v2, ...]——非嵌套对结构（brief 旧稿假设嵌套，按真实协议修正）。
pub fn parse_xread_group(value: ::redis::Value) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let ::redis::Value::Array(streams) = value else {
        return out;
    };
    for stream in streams {
        let ::redis::Value::Array(parts) = stream else {
            continue;
        };
        if parts.len() < 2 {
            continue;
        }
        let ::redis::Value::Array(entries) = &parts[1] else {
            continue;
        };
        for entry in entries {
            // entry = [entry-id, fields]——fields 即扁平交替字段数组
            let ::redis::Value::Array(entry_parts) = entry else {
                continue;
            };
            if entry_parts.len() < 2 {
                continue;
            }
            let ::redis::Value::Array(fields) = &entry_parts[1] else {
                continue;
            };
            for pair in fields.chunks(2) {
                if pair.len() < 2 {
                    continue;
                }
                let field =
                    ::redis::from_redis_value::<Vec<u8>>(pair[0].clone()).unwrap_or_default();
                if field == b"d" {
                    let payload =
                        ::redis::from_redis_value::<Vec<u8>>(pair[1].clone()).unwrap_or_default();
                    out.push(payload);
                }
            }
        }
    }
    out
}

/// 组合装配体：一次连接探测产出一套三 trait 实现（均从同一 Client 派生）。
pub struct KvRedis {
    client: ::redis::Client,
    descriptor: crate::BackendDescriptor,
    manager: tokio::sync::OnceCell<::redis::aio::ConnectionManager>,
}

impl KvRedis {
    /// 连接并探测能力（cluster profile 的 kv 装配入口；addrs 非空由 config 校验保证）。
    pub async fn connect(addrs: &[String]) -> AppResult<Self> {
        let addr = addrs
            .first()
            .ok_or_else(|| AppError::Invalid("kv.addrs 不能为空".into()))?;
        let client = ::redis::Client::open(format!("redis://{addr}"))
            .map_err(|e| AppError::Invalid(format!("kv 地址非法 {addr}：{e}")))?;
        let descriptor = super::probe::probe_backend(&client).await?;
        Ok(Self {
            client,
            descriptor,
            manager: tokio::sync::OnceCell::new(),
        })
    }

    pub fn descriptor(&self) -> &crate::BackendDescriptor {
        &self.descriptor
    }

    pub fn cache(&self) -> RedisCache {
        RedisCache {
            kv: Arc::new(LazyManager {
                client: self.client.clone(),
                cell: self.manager.clone(),
            }),
        }
    }

    pub fn pubsub(&self) -> RedisPubSub {
        RedisPubSub {
            client: self.client.clone(),
        }
    }

    pub fn queue(&self) -> RedisQueue {
        RedisQueue {
            client: self.client.clone(),
        }
    }
    // 不提供 ping 方法（kv_core 定稿 Cache trait 无 ping，不新增探测口）：
    // 存活探测经 cache() 派生的 Cache trait 一次 set_with_ttl+get 往返完成（Task 11 装配的 probe_kv）。
}

/// 惰性 ConnectionManager 句柄：首次使用时建立，进程内复用、后台自动重连（降级恢复依赖）。
pub struct LazyManager {
    client: ::redis::Client,
    cell: tokio::sync::OnceCell<::redis::aio::ConnectionManager>,
}

impl LazyManager {
    async fn get(&self) -> AppResult<::redis::aio::ConnectionManager> {
        self.cell
            .get_or_try_init(|| self.client.get_connection_manager())
            .await
            .cloned()
            .map_err(|e| AppError::Upstream(format!("kv 连接管理器建立失败：{e}")))
    }
}

/// Cache trait 实现（计划 2 定稿签名：Cache<String, Vec<u8>>）：GET / SET PX（TTL 必填）。
#[derive(Clone)]
pub struct RedisCache {
    kv: Arc<LazyManager>,
}

#[async_trait::async_trait]
impl crate::Cache<String, Vec<u8>> for RedisCache {
    async fn get(&self, key: &String) -> AppResult<Option<Vec<u8>>> {
        let mut conn = self.kv.get().await?;
        ::redis::cmd("GET")
            .arg(key.as_str())
            .query_async(&mut conn)
            .await
            .map_err(kv_err)
    }

    async fn set_with_ttl(&self, key: String, value: Vec<u8>, ttl: Duration) -> AppResult<()> {
        let mut conn = self.kv.get().await?;
        ::redis::cmd("SET")
            .arg(key.as_str())
            .arg(value)
            .arg("PX")
            .arg(ttl.as_millis() as u64)
            .query_async::<()>(&mut conn)
            .await
            .map_err(kv_err)
    }
}

/// PubSub trait 实现：发布走普通连接，订阅走独占 PubSub 连接 → mpsc 桥接。
#[derive(Clone)]
pub struct RedisPubSub {
    client: ::redis::Client,
}

#[async_trait::async_trait]
impl crate::PubSub for RedisPubSub {
    async fn publish(&self, channel: &str, payload: &[u8]) -> AppResult<()> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(kv_err)?;
        ::redis::cmd("PUBLISH")
            .arg(channel)
            .arg(payload)
            .query_async::<i64>(&mut conn)
            .await
            .map_err(kv_err)
            .map(|_| ())
    }

    /// 订阅归一为 crate::Subscription（Stream<Message>）：独占 PubSub 连接 → mpsc → ReceiverStream。
    async fn subscribe(&self, channel: &str) -> AppResult<crate::Subscription> {
        let mut pubsub = self.client.get_async_pubsub().await.map_err(kv_err)?;
        pubsub.subscribe(channel).await.map_err(kv_err)?;
        let (tx, rx) = tokio::sync::mpsc::channel::<crate::Message>(64);
        let chan = channel.to_string();
        tokio::spawn(async move {
            // redis 1.8：into_on_message 消费连接返回自有流（借用版 on_message 需锚定 &mut self）
            let mut stream = pubsub.into_on_message();
            while let Some(msg) = stream.next().await {
                let message = crate::Message {
                    channel: chan.clone(),
                    payload: bytes::Bytes::from(msg.get_payload_bytes().to_vec()),
                };
                if tx.send(message).await.is_err() {
                    break; // 订阅方已释放
                }
            }
        });
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
}

/// Queue trait 实现（STREAMS）：XADD 入队；XREADGROUP 消费（消费组幂等创建）。
/// 预留语义（D9，2026-12-06 主控确认）：保留实现不删——V1 零消费者，二期任务编排
/// 走 adk-rust 内置 DurableRunStore/ScheduleStore（adk-session 自带 redis 后端），
/// 不消费本实现；Garnet 部署经启动探测禁用本路径（§3.3，能力位仅观测）。
const QUEUE_GROUP: &str = "adk";

#[derive(Clone)]
pub struct RedisQueue {
    client: ::redis::Client,
}

#[async_trait::async_trait]
impl crate::Queue<Vec<u8>> for RedisQueue {
    async fn enqueue(&self, topic: &str, value: Vec<u8>) -> AppResult<()> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(kv_err)?;
        ::redis::cmd("XADD")
            .arg(stream_key(topic))
            .arg("*")
            .arg("d")
            .arg(value)
            .query_async::<String>(&mut conn)
            .await
            .map_err(kv_err)
            .map(|_| ())
    }

    async fn dequeue(&self, topic: &str, max: usize) -> AppResult<Vec<Vec<u8>>> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(kv_err)?;
        // 消费组幂等创建（BUSYGROUP 视为已存在）
        let _ = ::redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(stream_key(topic))
            .arg(QUEUE_GROUP)
            .arg("0")
            .arg("MKSTREAM")
            .query_async::<()>(&mut conn)
            .await;
        // 消费者名用本组固定名（预留期单组消费；未来若有消费者启用时再扩展 per-consumer）
        let raw = ::redis::cmd("XREADGROUP")
            .arg("GROUP")
            .arg(QUEUE_GROUP)
            .arg("adk-consumer")
            .arg("COUNT")
            .arg(max as u64)
            .arg("STREAMS")
            .arg(stream_key(topic))
            .arg(">")
            .query_async::<::redis::Value>(&mut conn)
            .await
            .map_err(kv_err)?;
        // 预留期不 XACK：消息停留在 PEL（消费者 PEL 中可重投），V1 零消费者无实际影响；
        // 二期启用真实消费者时需补 XACK/显式确认接口（at-least-once 由调用方幂等消费）
        Ok(parse_xread_group(raw))
    }
}
