//! 主键生成抽象：应用层生成、时间有序、多节点免协调。
use std::sync::OnceLock;
use uuid::Uuid;

pub trait IdGenerator: Send + Sync {
    fn new_id(&self) -> Uuid;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UuidV7Generator;

impl IdGenerator for UuidV7Generator {
    fn new_id(&self) -> Uuid {
        Uuid::now_v7()
    }
}

static DEFAULT: OnceLock<UuidV7Generator> = OnceLock::new();

/// 便捷函数：使用进程级默认生成器。
pub fn new_id() -> Uuid {
    DEFAULT.get_or_init(|| UuidV7Generator).new_id()
}

/// 32 hex trace id（与 telemetry traceparent 同源口径；原 http-api error_map
/// 产物，item 170 期 3 随 audit 实现面并入 auth 下沉——L0 id 基元，trace 关联
/// 的唯一生成出口）。
pub fn new_trace_id() -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(Uuid::now_v7().as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}
