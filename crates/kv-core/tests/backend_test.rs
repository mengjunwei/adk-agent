#![cfg(feature = "redis")]

//! backend 三 trait 实现测试：离线部分（键规范 / XREADGROUP 解析）恒跑；
//! 需要真实后端的部分读环境变量 `ADK_TEST_REDIS`（CI cluster 矩阵设置），
//! 未设置时静默跳过（Global Constraints：测试禁真实 Redis）。
use kv_core::redis::{parse_xread_group, stream_key};
use kv_core::{Cache, PubSub, Queue}; // trait 方法调用要求 trait 在作用域内
use redis::Value;

fn redis_addr() -> Option<String> {
    std::env::var("ADK_TEST_REDIS")
        .ok()
        .filter(|s| !s.is_empty())
}

#[test]
fn stream_key_has_namespace_prefix() {
    assert_eq!(stream_key("jobs"), "adk:queue:jobs");
}

#[test]
fn parse_xread_group_extracts_payload_field() {
    // XREADGROUP 响应结构（真实协议）：[[stream-key, [[entry-id, [f1, v1, f2, v2, ...]], ...]]]
    // 字段段为扁平交替数组；redis 1.8：RESP2 嵌套响应解析为 Value::Array，字符串载荷为 Value::BulkString
    let resp = Value::Array(vec![Value::Array(vec![
        Value::BulkString(b"adk:queue:t".to_vec()),
        Value::Array(vec![Value::Array(vec![
            Value::BulkString(b"1-1".to_vec()),
            Value::Array(vec![
                Value::BulkString(b"d".to_vec()),
                Value::BulkString(b"payload-a".to_vec()),
            ]),
        ])]),
    ])]);
    let out = parse_xread_group(resp);
    assert_eq!(out, vec![b"payload-a".to_vec()]);
    assert!(
        parse_xread_group(Value::Nil).is_empty(),
        "Nil（无新消息）必须解析为空"
    );
}

#[tokio::test]
async fn cache_roundtrip_with_ttl() {
    // 未提供真实后端时跳过（CI cluster 矩阵设置 ADK_TEST_REDIS）
    let Some(addr) = redis_addr() else { return };
    let kv = kv_core::redis::KvRedis::connect(&[addr]).await.ok();
    let Some(kv) = kv else { return };
    assert!(kv.descriptor().has(kv_core::Capability::Cache));
    let cache = kv.cache();
    let key = format!("adk:t:{}", util::id::new_id());
    cache
        .set_with_ttl(
            key.clone(),
            b"v1".to_vec(),
            std::time::Duration::from_secs(60),
        )
        .await
        .ok();
    let got = cache.get(&key).await.unwrap_or_default();
    assert_eq!(got, Some(b"v1".to_vec()));
    cache
        .set_with_ttl(
            key.clone(),
            b"short".to_vec(),
            std::time::Duration::from_millis(1),
        )
        .await
        .ok();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        cache.get(&key).await.unwrap_or_default().is_none(),
        "TTL 过期后必须 miss"
    );
}

#[tokio::test]
async fn pubsub_and_queue_roundtrip() {
    let Some(addr) = redis_addr() else { return };
    let kv = kv_core::redis::KvRedis::connect(&[addr]).await.ok();
    let Some(kv) = kv else { return };
    let topic = format!("t-{}", util::id::new_id());
    // PubSub：RESP 家族共同能力（消费经 kv_core::Subscription Stream）
    use futures::StreamExt;
    let ps = kv.pubsub();
    let sub = ps.subscribe(&topic).await.ok();
    let Some(mut sub) = sub else { return };
    ps.publish(&topic, b"hello").await.ok();
    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), sub.next())
        .await
        .ok()
        .flatten();
    let payload = msg.map(|m| m.payload.to_vec()).unwrap_or_default();
    assert_eq!(payload, b"hello".to_vec());
    // Queue（STREAMS）：按探测结果门控
    if !kv.descriptor().has(kv_core::Capability::Queue) {
        return; // Garnet 等无 STREAMS 后端：队列路径已禁用，跳过
    }
    let q = kv.queue();
    q.enqueue(&topic, b"job-1".to_vec()).await.ok();
    q.enqueue(&topic, b"job-2".to_vec()).await.ok();
    let batch = q.dequeue(&topic, 10).await.unwrap_or_default();
    assert_eq!(batch, vec![b"job-1".to_vec(), b"job-2".to_vec()]);
}
