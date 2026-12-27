#![cfg(feature = "redis")]

use kv_core::Capability;
use kv_core::redis::{descriptor_from_probes, parse_server_kind};

#[test]
fn parse_server_kind_recognizes_redis() {
    let info = "# Server\r\nredis_version:7.2.4\r\nredis_mode:standalone\r\nrun_id:abc\r\n";
    assert_eq!(parse_server_kind(info), "redis");
}

#[test]
fn parse_server_kind_recognizes_garnet_and_valkey() {
    let garnet = "# Server\r\nredis_version:7.0.5\r\nserver:garnet\r\n";
    assert_eq!(parse_server_kind(garnet), "garnet");
    let valkey = "# Server\r\nserver:valkey\r\nredis_version:7.2.5\r\n";
    assert_eq!(parse_server_kind(valkey), "valkey");
    assert_eq!(parse_server_kind(""), "resp"); // 无法识别时给中性标识
}

#[test]
fn descriptor_matrix_follows_streams_probe() {
    // 设计 §3.3 矩阵：RESP 家族 Cache/PubSub 恒可用；Queue/Streams 由 STREAMS 实测决定
    let redis7 = descriptor_from_probes("redis", true);
    assert!(redis7.has(Capability::Cache));
    assert!(redis7.has(Capability::PubSub));
    assert!(redis7.has(Capability::Queue));
    let garnet = descriptor_from_probes("garnet", false); // Garnet 无 STREAMS
    assert!(garnet.has(Capability::Cache) && garnet.has(Capability::PubSub));
    assert!(
        !garnet.has(Capability::Queue),
        "无 STREAMS 时必须禁用队列依赖路径"
    );
    assert_eq!(garnet.backend, "garnet");
}
