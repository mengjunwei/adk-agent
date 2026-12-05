//! bus 集成测试：会话事件路由、失效广播、traceparent 注入/提取。
use bus::EventBus;
use kv_memory::MemoryPubSub;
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
