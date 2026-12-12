//! bus：kv PubSub 封装——跨节点 SSE 事件转发（sticky 路由）与缓存/配置失效广播。
//! 载荷 JSON：{"traceparent":"00-..","event":{..}}；W3C traceparent 注入/提取由 telemetry 编解码。
use sha2::{Digest, Sha256};
use std::sync::Arc;
use telemetry::traceparent::{self, TraceContext};
use tokio::sync::mpsc;
use util::{AppError, AppResult};
use uuid::Uuid;

pub const SESSION_TOPIC_PREFIX: &str = "session:";
pub const INVALIDATION_TOPIC_PREFIX: &str = "invalidate:";

fn session_topic(session_id: Uuid) -> String {
    format!("{SESSION_TOPIC_PREFIX}{session_id}")
}

fn invalidation_topic(tenant_id: Uuid) -> String {
    format!("{INVALIDATION_TOPIC_PREFIX}{tenant_id}")
}

/// 生成高熵 traceparent：trace_id/span_id 取自 UUIDv7 摘要（时间可关联 + 随机段），采样位置 1。
pub fn new_traceparent() -> TraceContext {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    TraceContext {
        trace_id: hex_prefix(&da, 16),
        span_id: hex_prefix(&db, 8),
        flags: 1,
    }
}

fn hex_prefix(bytes: &[u8], n: usize) -> String {
    bytes.iter().take(n).map(|b| format!("{b:02x}")).collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BusPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    traceparent: Option<String>,
    event: SsePayload,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum SsePayload {
    // Box 间接层（clippy::large_enum_variant，1.99 新 lint）：SseEvent 体量远超
    // Keys 变体——装箱压缩枚举尺寸；serde 透传 Box 序列化，untagged 形态不变
    Event(Box<wire::SseEvent>),
    Keys(Vec<String>),
}

/// Clone 廉价（内部 Arc<dyn PubSub> 共享）：run SSE 的 BusSink 每请求克隆一份
/// （Task 11 run.rs），订阅/发布语义不变。
#[derive(Clone)]
pub struct EventBus {
    ps: Arc<dyn kv_core::PubSub>,
}

impl EventBus {
    pub fn new(ps: Arc<dyn kv_core::PubSub>) -> Self {
        Self { ps }
    }

    /// 发布会话 SSE 事件到 topic `session:{id}`（执行节点与网关节点共用同一通道）。
    pub async fn publish_session_event(
        &self,
        session_id: Uuid,
        event: wire::SseEvent,
    ) -> AppResult<()> {
        let payload = BusPayload {
            traceparent: Some(traceparent::format(&new_traceparent())),
            event: SsePayload::Event(Box::new(event)),
        };
        let bytes = encode(&payload)?;
        self.ps.publish(&session_topic(session_id), &bytes).await
    }

    /// 订领会话事件（跨节点转发：任意节点发布，本订阅者收到后下发本端 SSE 连接）。
    pub async fn subscribe_session(
        &self,
        session_id: Uuid,
    ) -> AppResult<mpsc::Receiver<wire::SseEvent>> {
        let mut raw = self.ps.subscribe(&session_topic(session_id)).await?; // Subscription(Stream<Message>)
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(msg) = raw.next().await {
                let Some(BusPayload {
                    event: SsePayload::Event(ev),
                    ..
                }) = decode(&msg.payload)
                else {
                    continue;
                };
                if tx.send(*ev).await.is_err() {
                    break; // SSE 连接已断，退出转发
                }
            }
        });
        Ok(rx)
    }

    /// 广播配置失效（MCP/规则/模型变更热生效，§5.5 DB 内配置读取路径）。
    pub async fn publish_invalidation(&self, tenant_id: Uuid, keys: &[String]) -> AppResult<()> {
        let payload = BusPayload {
            traceparent: None,
            event: SsePayload::Keys(keys.to_vec()),
        };
        let bytes = encode(&payload)?;
        self.ps
            .publish(&invalidation_topic(tenant_id), &bytes)
            .await
    }

    pub async fn subscribe_invalidations(
        &self,
        tenant_id: Uuid,
    ) -> AppResult<mpsc::Receiver<Vec<String>>> {
        let mut raw = self.ps.subscribe(&invalidation_topic(tenant_id)).await?; // Subscription(Stream<Message>)
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(msg) = raw.next().await {
                let Some(BusPayload {
                    event: SsePayload::Keys(keys),
                    ..
                }) = decode(&msg.payload)
                else {
                    continue;
                };
                if tx.send(keys).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }

    /// 发布团队工具集失效（组织基座 Task 3.2）：MCP/skill 变更面 →
    /// TeamToolsetSource 缓存清空（全局 topic——失效源不携带租户，源不枚举租户）。
    pub async fn publish_toolset_invalidation(&self) -> AppResult<()> {
        let payload = BusPayload {
            traceparent: None,
            event: SsePayload::Keys(vec!["team_toolsets".into()]),
        };
        let bytes = encode(&payload)?;
        self.ps.publish(&toolset_invalidation_topic(), &bytes).await
    }

    /// 订领团队工具集失效（TeamToolsetSource 装配期一次性启动）。
    pub async fn subscribe_toolset_invalidation(&self) -> AppResult<mpsc::Receiver<Vec<String>>> {
        let mut raw = self
            .ps
            .subscribe(&toolset_invalidation_topic())
            .await?; // Subscription(Stream<Message>)
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(msg) = raw.next().await {
                let Some(BusPayload {
                    event: SsePayload::Keys(keys),
                    ..
                }) = decode(&msg.payload)
                else {
                    continue;
                };
                if tx.send(keys).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

/// 团队工具集失效 topic（进程无关全局——失效源与订阅者跨节点一致）。
fn toolset_invalidation_topic() -> String {
    "org:team_toolsets".into()
}

/// 从载荷提取 W3C traceparent（跨节点 SSE 转发不断链，§6.3）。
pub fn extract_traceparent(payload: &[u8]) -> Option<TraceContext> {
    let p: BusPayload = serde_json::from_slice(payload).ok()?;
    let s = p.traceparent?;
    traceparent::parse(&s).ok()
}

fn encode(p: &BusPayload) -> AppResult<Vec<u8>> {
    serde_json::to_vec(p).map_err(|e| AppError::Internal(format!("bus 载荷编码失败：{e}")))
}

fn decode(bytes: &[u8]) -> Option<BusPayload> {
    serde_json::from_slice(bytes).ok()
}

/// 测试辅助：构造带 traceparent 的载荷字节（供注入/提取断言）。
pub fn test_payload_bytes(event: &wire::SseEvent) -> Vec<u8> {
    let value = serde_json::to_value(event).unwrap_or_default();
    let Ok(event) = serde_json::from_value::<SsePayload>(value) else {
        return Vec::new();
    };
    let payload = BusPayload {
        traceparent: Some(traceparent::format(&new_traceparent())),
        event,
    };
    encode(&payload).unwrap_or_default()
}
