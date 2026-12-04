//! kv-core 能力矩阵与类型契约测试（设计 §3.3）。
use kv_core::{BackendDescriptor, Capability};

#[test]
fn capability_matrix_matches_design() {
    let redis = BackendDescriptor::detect("redis");
    assert!(
        redis.has(Capability::Cache)
            && redis.has(Capability::PubSub)
            && redis.has(Capability::Streams)
    );
    let valkey = BackendDescriptor::detect("valkey");
    assert!(valkey.has(Capability::Queue) && valkey.has(Capability::Streams));
    // Garnet 无 STREAMS：队列路径须禁用（设计 §3.3）
    let garnet = BackendDescriptor::detect("garnet");
    assert!(garnet.has(Capability::Cache) && garnet.has(Capability::PubSub));
    assert!(
        !garnet.has(Capability::Streams),
        "Garnet 无 STREAMS 必须反映在矩阵"
    );
    // 内存后端：进程内队列可用（solo/测试）
    let memory = BackendDescriptor::detect("memory");
    assert!(
        memory.has(Capability::Cache)
            && memory.has(Capability::PubSub)
            && memory.has(Capability::Queue)
    );
}

#[test]
fn unknown_backend_has_no_capabilities() {
    let unknown = BackendDescriptor::detect("weird-kv");
    assert!(unknown.capabilities.is_empty());
    assert!(!unknown.has(Capability::Cache));
}

#[test]
fn message_type_is_constructible() {
    // 类型契约锚定：channel + Bytes 载荷（bus 的 trace context 注入就在 payload 上叠加）
    let m = kv_core::Message {
        channel: "session.ev".into(),
        payload: bytes::Bytes::from_static(b"{}"),
    };
    assert_eq!(m.channel, "session.ev");
    assert_eq!(&m.payload[..], b"{}");
}
