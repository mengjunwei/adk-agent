//! bus 集成测试：会话事件路由、失效广播、traceparent 注入/提取、断线重订阅（H1-a）。
use bus::EventBus;
use kv_core::memory::MemoryPubSub;
use std::sync::Arc;
use wire::SseEvent;

fn bus() -> EventBus {
    EventBus::new(Arc::new(MemoryPubSub::new(64)))
}

#[tokio::test]
async fn session_event_roundtrip() {
    let b = bus();
    let mut rx = b
        .subscribe_session(uuid::Uuid::now_v7())
        .await
        .ok()
        .unwrap_or_else(|| panic!("订阅失败"));
    let sid = uuid::Uuid::now_v7();
    let mut rx2 = b
        .subscribe_session(sid)
        .await
        .ok()
        .unwrap_or_else(|| panic!("订阅失败"));
    b.publish_session_event(
        sid,
        SseEvent::TextDelta {
            delta: "你好".into(),
        },
    )
    .await
    .ok();
    let got = rx2.recv().await;
    assert!(got.is_some(), "本会话订阅者必须收到事件");
    rx.try_recv().ok(); // 排空
    assert!(rx.try_recv().is_err(), "其他会话订阅者不得收到");
}

#[tokio::test]
async fn traceparent_injected_and_extracted() {
    let tp = bus::new_traceparent();
    assert_eq!(
        telemetry::traceparent::format(&tp).len(),
        55,
        "00-{{32}}-{{16}}-{{2}}"
    );
    let payload = bus::test_payload_bytes(&SseEvent::TextDelta { delta: "r".into() });
    let extracted = bus::extract_traceparent(&payload);
    assert!(extracted.is_some(), "载荷必须携带 traceparent");
}

#[tokio::test]
async fn invalidation_broadcast() {
    let b = bus();
    let tenant = uuid::Uuid::now_v7();
    let mut rx = b
        .subscribe_invalidations(tenant)
        .await
        .ok()
        .unwrap_or_else(|| panic!("订阅失败"));
    b.publish_invalidation(tenant, &["mcp_servers".into(), "shell_rules".into()])
        .await
        .ok();
    let keys = rx.recv().await.unwrap_or_default();
    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&"mcp_servers".to_string()));
}

#[tokio::test]
async fn subscribe_before_publish_delivers_multiple() {
    let b = bus();
    let sid = uuid::Uuid::now_v7();
    let mut rx = b
        .subscribe_session(sid)
        .await
        .ok()
        .unwrap_or_else(|| panic!("订阅失败"));
    for i in 0..3 {
        b.publish_session_event(
            sid,
            SseEvent::TextDelta {
                delta: i.to_string(),
            },
        )
        .await
        .ok();
    }
    // 转发为 spawn 的 pump 任务，publish 返回不等于消息已入 mpsc——带超时逐条接收
    let mut n = 0;
    for _ in 0..3 {
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
        assert!(got.is_ok(), "2 秒内必须收到第 {} 条事件", n + 1);
        if got.ok().is_some() {
            n += 1;
        }
    }
    // 排空检查：恰好 3 条，无多余事件
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(rx.try_recv().is_err(), "不得有多余事件");
    assert_eq!(n, 3, "三条事件必须全部送达（保序通道）");
}

// ---------------------------------------------------------------------------
// 断线重订阅（H1-a）：脚本化订阅后端注入「断线 → 重订 → 续达」全链
// ---------------------------------------------------------------------------

/// 脚本段：每次 `subscribe` 按序消费一段；耗尽后默认 Live。
enum Script {
    /// 断线注入段：先投递既定载荷（合法 BusPayload 字节），随后发送端关闭——
    /// 流在投完后终结，模拟独占 pubsub 连接断开。
    Drop(Vec<Vec<u8>>),
    /// 订阅失败段：`subscribe` 直接报错，模拟上游不可达（重订请求被拒）。
    Fail,
    /// 存活段：新建通道挂入 live 表；`publish` 经 live 表可达，模拟重订成功。
    Live,
}

/// 断线注入订阅后端：`close_lives` 模拟服务端主动断开全部活连接（发送端关闭→流终结）。
struct ScriptedPubSub {
    scripts: tokio::sync::Mutex<Vec<Script>>,
    live_txs: std::sync::Mutex<Vec<Option<futures::channel::mpsc::Sender<kv_core::Message>>>>,
    subscribes: std::sync::atomic::AtomicUsize,
}

impl ScriptedPubSub {
    fn new(scripts: Vec<Script>) -> Self {
        Self {
            scripts: tokio::sync::Mutex::new(scripts),
            live_txs: std::sync::Mutex::new(Vec::new()),
            subscribes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn subscribe_count(&self) -> usize {
        self.subscribes.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 关闭全部 Live 段的发送端（流终结注入——pump 的 next() 返回 None）。
    fn close_lives(&self) {
        self.live_txs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .for_each(|s| {
                *s = None;
            });
    }
}

#[async_trait::async_trait]
impl kv_core::PubSub for ScriptedPubSub {
    async fn publish(&self, channel: &str, payload: &[u8]) -> util::AppResult<()> {
        let msg = kv_core::Message {
            channel: channel.to_string(),
            payload: bytes::Bytes::copy_from_slice(payload),
        };
        for tx in self
            .live_txs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flatten()
        {
            let _ = tx.clone().try_send(msg.clone());
        }
        Ok(())
    }

    async fn subscribe(&self, channel: &str) -> util::AppResult<kv_core::Subscription> {
        self.subscribes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let script = {
            let mut guard = self.scripts.lock().await;
            if guard.is_empty() {
                Script::Live
            } else {
                guard.remove(0)
            }
        };
        let (tx, rx) = futures::channel::mpsc::channel::<kv_core::Message>(16);
        match script {
            Script::Drop(payloads) => {
                for p in payloads {
                    let _ = tx.clone().try_send(kv_core::Message {
                        channel: channel.to_string(),
                        payload: bytes::Bytes::from(p),
                    });
                }
                drop(tx); // 发送端关闭：投完既定载荷即流终结（断线注入）
            }
            Script::Fail => {
                drop(tx);
                drop(rx);
                return Err(util::AppError::Upstream("订阅被拒（断线注入）".into()));
            }
            Script::Live => {
                self.live_txs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Some(tx));
            }
        }
        Ok(Box::pin(rx))
    }
}

/// 全链：断线注入 → 退避重订（含一次订阅失败）→ 恢复后事件续达。
#[tokio::test]
async fn stream_end_resubscribes_and_resumes_events() {
    let e1 = SseEvent::TextDelta { delta: "1".into() };
    let e2 = SseEvent::TextDelta { delta: "2".into() };
    let ps = Arc::new(ScriptedPubSub::new(vec![
        // 首订段：送达 E1 后流终结（断线注入）
        Script::Drop(vec![bus::test_payload_bytes(&e1)]),
        // 重订第 1 拍：上游不可达，订阅失败（退避路径覆盖）
        Script::Fail,
        // 重订第 2 拍：成功建立新订阅（此后脚本耗尽默认 Live）
        Script::Live,
    ]));
    let b = EventBus::new(ps.clone()).with_reconnect_backoff(
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(20),
    );
    let sid = uuid::Uuid::now_v7();
    let mut rx = b
        .subscribe_session(sid)
        .await
        .ok()
        .unwrap_or_else(|| panic!("首订必须成功"));
    // 断线前：E1 经首段送达
    let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
    assert!(got.is_ok(), "断线前事件必须送达");
    // 断线后：pump 退避重订——第 2 次失败、第 3 次成功（Live）
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while ps.subscribe_count() < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "2 秒内必须完成重订（含失败重试，实际订阅次数 {}）",
            ps.subscribe_count()
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // 恢复后发布 E2：同一 rx 续达（无缝续流）
    b.publish_session_event(sid, e2).await.ok();
    let resumed = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
    assert!(
        resumed.is_ok() && resumed.ok().flatten().is_some(),
        "重订成功后事件必须续达同一接收端"
    );
}

/// 接收端已关闭时流终结不得触发重订（pump 退出条件——不空转打无效订阅）。
#[tokio::test]
async fn stream_end_with_closed_receiver_stops_without_resubscribe() {
    let ps = Arc::new(ScriptedPubSub::new(vec![Script::Live]));
    let b = EventBus::new(ps.clone()).with_reconnect_backoff(
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(20),
    );
    let sid = uuid::Uuid::now_v7();
    let rx = b
        .subscribe_session(sid)
        .await
        .ok()
        .unwrap_or_else(|| panic!("首订必须成功"));
    drop(rx); // 接收端释放（SSE 断开同构）
    // 活连接被服务端断开（发送端关闭 → 流终结）；此时接收端已不在
    ps.close_lives();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        ps.subscribe_count(),
        1,
        "流终结但接收端已关闭：必须退出，不得重订"
    );
}
