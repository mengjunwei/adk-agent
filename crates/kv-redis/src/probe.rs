//! 后端能力探测（设计 §3.3 矩阵）：启动 PING 确认可达，XADD 实测 STREAMS 决定 Queue 能力。
//! 服务端品牌标识仅作观测用途；能力降级以行为实测为准（不靠品牌硬编码）。
use util::{AppError, AppResult};

/// 从 INFO server 输出解析后端标识。
/// 识别顺序：显式 server:name（valkey/garnet/dragonfly）→ redis_version → 中性 "resp"。
pub fn parse_server_kind(info: &str) -> String {
    let mut lower_server_line = String::new();
    let mut has_redis_version = false;
    for line in info.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("server:") {
            lower_server_line = rest.trim().to_ascii_lowercase();
        }
        if line.starts_with("redis_version:") {
            has_redis_version = true;
        }
    }
    for known in ["garnet", "dragonfly", "valkey"] {
        if lower_server_line.contains(known) {
            return known.to_string();
        }
    }
    if has_redis_version {
        "redis".to_string()
    } else {
        "resp".to_string()
    }
}

/// 能力矩阵落地（运行期探测覆盖计划 2 的静态 detect 基线）：
/// PING 通过即 Cache/PubSub 可用（RESP 家族共同子集）；STREAMS 实测决定 Queue/Streams。
pub fn descriptor_from_probes(kind: &str, streams_ok: bool) -> kv_core::BackendDescriptor {
    let mut capabilities = vec![kv_core::Capability::Cache, kv_core::Capability::PubSub]; // bus 只依赖 PubSub（§3.3）
    if streams_ok {
        capabilities.push(kv_core::Capability::Queue);
        capabilities.push(kv_core::Capability::Streams);
    }
    kv_core::BackendDescriptor {
        backend: kind.to_string(),
        capabilities,
    }
}

/// 启动探测：PING → INFO → XADD 试探（成功即支持 STREAMS）→ DEL 清理试探键。
pub async fn probe_backend(client: &redis::Client) -> AppResult<kv_core::BackendDescriptor> {
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|e| AppError::Upstream(format!("kv 后端连接失败：{e}")))?;
    redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .map_err(|e| AppError::Upstream(format!("kv 后端 PING 失败：{e}")))?;
    let info: String = redis::cmd("INFO")
        .arg("server")
        .query_async(&mut conn)
        .await
        .unwrap_or_default();
    let probe_key = format!("adk:probe:{}", util::id::new_id());
    let streams_ok = redis::cmd("XADD")
        .arg(&probe_key)
        .arg("*")
        .arg("v")
        .arg("1")
        .query_async::<String>(&mut conn)
        .await
        .is_ok();
    let _ = redis::cmd("DEL")
        .arg(&probe_key)
        .query_async::<()>(&mut conn)
        .await;
    Ok(descriptor_from_probes(
        &parse_server_kind(&info),
        streams_ok,
    ))
}
