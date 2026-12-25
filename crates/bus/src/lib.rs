//! bus：kv PubSub 封装——跨节点 SSE 事件转发（sticky 路由）与缓存/配置失效广播。
//! 载荷 JSON：{"traceparent":"00-..","event":{..}}；W3C traceparent 注入/提取由 telemetry 编解码。
//!
//! 断线重订阅（HA H1-a）：kv-redis 的 PubSub 订阅是独占一次性连接，连接断则流终结。
//! 本层 pump 循环把「流终结」从静默退出升级为退避重订同一 topic 续流（接收端关闭
//! 才真正退出）——重订成功前断连窗口内发布的消息不补投（Redis pubsub 至多一次语义）。
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use telemetry::traceparent::{self, TraceContext};
use tokio::sync::mpsc;
use util::{AppError, AppResult};
use uuid::Uuid;

/// 重订退避缺省档（指数翻倍）：初始 500ms、上限 10s——上游短暂抖动快速回连，
/// 长时断链不空转打爆重订频率。
const RECONNECT_INIT: Duration = Duration::from_millis(500);
const RECONNECT_MAX: Duration = Duration::from_secs(10);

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
    /// 重订退避档（初始/上限）：缺省 500ms→10s；测试可经
    /// [`EventBus::with_reconnect_backoff`] 调快。
    reconnect_init: Duration,
    reconnect_max: Duration,
}

impl EventBus {
    pub fn new(ps: Arc<dyn kv_core::PubSub>) -> Self {
        Self {
            ps,
            reconnect_init: RECONNECT_INIT,
            reconnect_max: RECONNECT_MAX,
        }
    }

    /// 重订退避档定制（装配/测试旋钮）：初始间隔与上限间隔。初始值同时是流终结
    /// 后的第一拍延迟与每次成功送达后的复位值；上限封顶指数增长。
    pub fn with_reconnect_backoff(mut self, init: Duration, max: Duration) -> Self {
        self.reconnect_init = init;
        self.reconnect_max = max;
        self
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
    /// 断线自动重订续流（H1-a；语义见 [`forward_loop`]）。
    pub async fn subscribe_session(
        &self,
        session_id: Uuid,
    ) -> AppResult<mpsc::Receiver<wire::SseEvent>> {
        let topic = session_topic(session_id);
        let (tx, rx) = mpsc::channel(256);
        // 首订失败上抛（建立期错误保持既有契约：调用方当场感知）；建立后的断线
        // 由 pump 退避重订，不再静默终结
        let first = self.ps.subscribe(&topic).await?;
        self.spawn_forward(topic, first, tx, |msg| {
            let Some(BusPayload {
                event: SsePayload::Event(ev),
                ..
            }) = decode(&msg.payload)
            else {
                return None;
            };
            Some(*ev)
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
        let topic = invalidation_topic(tenant_id);
        let (tx, rx) = mpsc::channel(64);
        let first = self.ps.subscribe(&topic).await?;
        self.spawn_forward(topic, first, tx, |msg| {
            let Some(BusPayload {
                event: SsePayload::Keys(keys),
                ..
            }) = decode(&msg.payload)
            else {
                return None;
            };
            Some(keys)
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
    /// 订领团队工具集失效（TeamToolsetSource 装配期一次性启动；断线自动重订续流）。
    pub async fn subscribe_toolset_invalidation(&self) -> AppResult<mpsc::Receiver<Vec<String>>> {
        let topic = toolset_invalidation_topic();
        let (tx, rx) = mpsc::channel(16);
        let first = self.ps.subscribe(&topic).await?;
        self.spawn_forward(topic, first, tx, |msg| {
            let Some(BusPayload {
                event: SsePayload::Keys(keys),
                ..
            }) = decode(&msg.payload)
            else {
                return None;
            };
            Some(keys)
        });
        Ok(rx)
    }

    /// spawn 转发泵（断线重订）：首订流交泵接管，终结后按本实例退避档重订续流。
    fn spawn_forward<T>(
        &self,
        topic: String,
        first: kv_core::Subscription,
        tx: mpsc::Sender<T>,
        decode: impl FnMut(&kv_core::Message) -> Option<T> + Send + 'static,
    ) where
        T: Send + 'static,
    {
        tokio::spawn(forward_loop(
            Arc::clone(&self.ps),
            topic,
            first,
            tx,
            decode,
            self.reconnect_init,
            self.reconnect_max,
        ));
    }
}

/// 订阅消费泵（H1-a 断线重订阅）：消费订阅流逐条解码下发；流终结（连接断/服务端
/// 踢除）不是终点——接收端仍存活时按指数退避重订同一 topic 续流，退避在每次成功
/// 送达与每次重订成功后复位。退出条件只有「接收端已关闭」（SSE 断开/订阅方释放）。
///
/// 已知语义边界：重订成功前断连窗口内发布的消息不补投（Redis pubsub 至多一次，
/// 无持久化游标）——本件保证的是「恢复后续流」，不是零丢失。
async fn forward_loop<T>(
    ps: Arc<dyn kv_core::PubSub>,
    topic: String,
    mut sub: kv_core::Subscription,
    tx: mpsc::Sender<T>,
    mut decode: impl FnMut(&kv_core::Message) -> Option<T>,
    reconnect_init: Duration,
    reconnect_max: Duration,
) {
    use futures::StreamExt;
    let mut backoff = reconnect_init;
    loop {
        loop {
            let msg = tokio::select! {
                // 409/提前释放订阅但会话暂无后续消息时也能立即回收 forward_loop 与底层订阅（B.3）。
                _ = tx.closed() => return,
                next = sub.next() => next,
            };
            let Some(msg) = msg else { break };
            let Some(item) = decode(&msg) else {
                continue;
            };
            if tx.send(item).await.is_err() {
                return; // 接收端已释放（SSE 断开/订阅方关闭），退出不重订
            }
            backoff = reconnect_init; // 链路健康证据，退避复位
        }
        // 流终结：接收端若也已关闭，重订无意义，直接退出
        if tx.is_closed() {
            return;
        }
        tracing::warn!(
            topic = %topic,
            backoff_ms = backoff.as_millis() as u64,
            "bus 订阅流终结（连接断开），退避后重订"
        );
        tokio::select! {
            _ = tx.closed() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(reconnect_max);
        if tx.is_closed() {
            return; // 退避期间接收端关闭
        }
        match ps.subscribe(&topic).await {
            Ok(s) => {
                sub = s;
                backoff = reconnect_init;
            }
            Err(e) => {
                // 重订失败保持退避节奏继续（下一轮 sleep 后再试；backoff 已在上
                // 一拍翻倍）——订阅面故障与链路抖动同一退避路径收敛
                tracing::warn!(topic = %topic, error = %e, "bus 重订失败，继续退避重试");
            }
        }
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
