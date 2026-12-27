//! kv-memory 后端行为测试（solo/测试后端；跨节点不可见是已知边界）。
use kv_core::memory::{MemoryCache, MemoryPubSub, MemoryQueue};
use kv_core::{Cache, PubSub, Queue};
use std::time::Duration;

#[tokio::test]
async fn cache_set_get_roundtrip() {
    let c = MemoryCache::<String, String>::new(128);
    let set = c
        .set_with_ttl("authz:u1".into(), "allow".into(), Duration::from_secs(60))
        .await;
    assert!(set.is_ok());
    let v = c.get(&"authz:u1".to_string()).await.ok().flatten();
    assert_eq!(v.as_deref(), Some("allow"));
    let miss = c.get(&"nope".to_string()).await.ok().flatten();
    assert!(miss.is_none());
}

#[tokio::test]
async fn cache_entry_expires_after_ttl() {
    let c = MemoryCache::<String, i32>::new(128);
    c.set_with_ttl("k".into(), 7, Duration::from_millis(20))
        .await
        .ok();
    // TTL 过后必然 miss（moka per-entry 过期惰性+主动混合，等待窗口给足）
    tokio::time::sleep(Duration::from_millis(200)).await;
    let v = c.get(&"k".to_string()).await.ok().flatten();
    assert!(v.is_none(), "过期条目必须不可见");
}

#[tokio::test]
async fn pubsub_broadcasts_to_all_subscribers() {
    let ps = MemoryPubSub::new(64);
    let mut s1 = ps.subscribe("session.ev").await.ok();
    let mut s2 = ps.subscribe("session.ev").await.ok();
    assert!(s1.is_some() && s2.is_some());
    let pub_ok = ps.publish("session.ev", br#"{"a":1}"#).await;
    assert!(pub_ok.is_ok());
    use tokio_stream::StreamExt;
    let m1 = match s1.take() {
        Some(mut s) => s.next().await,
        None => None,
    };
    let m2 = match s2.take() {
        Some(mut s) => s.next().await,
        None => None,
    };
    assert!(m1.is_some() && m2.is_some(), "两个订阅者都必须收到");
    let m1 = m1.unwrap_or_else(|| kv_core::Message {
        channel: String::new(),
        payload: bytes::Bytes::new(),
    });
    assert_eq!(m1.channel, "session.ev");
    assert_eq!(&m1.payload[..], br#"{"a":1}"#);
}

#[tokio::test]
async fn queue_is_fifo_and_empty_topic_returns_empty() {
    let q: MemoryQueue<u32> = MemoryQueue::new();
    assert!(q.enqueue("jobs", 1u32).await.is_ok());
    q.enqueue("jobs", 2u32).await.ok();
    q.enqueue("jobs", 3u32).await.ok();
    let batch = q.dequeue("jobs", 2).await.unwrap_or_default();
    assert_eq!(batch, vec![1, 2], "FIFO 且 max 截断");
    let rest = q.dequeue("jobs", 10).await.unwrap_or_default();
    assert_eq!(rest, vec![3]);
    let empty = q.dequeue("no-such-topic", 5).await.unwrap_or_default();
    assert!(empty.is_empty(), "空话题返回空 Vec 而非错误");
}

#[tokio::test]
async fn publish_to_channel_without_subscribers_is_ok() {
    // Redis 语义：无人订阅的频道 publish 静默成功（缓存失效广播的常态）
    let ps = MemoryPubSub::new(64);
    assert!(ps.publish("nobody.listens", b"x").await.is_ok());
}
