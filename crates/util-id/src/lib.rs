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
