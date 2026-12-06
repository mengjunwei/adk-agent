//! 板身份（D9 剥离版）：cortex 的 `{thread_id}::{agent_path}` 两段身份退化为
//! `session_id` 单段——板的一切读写收束到构建期绑定的身份，工具无法伪造。
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BoardIdentity {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    /// 发帖/订阅者会话（cortex 的 thread_id + agent_path 剥离合并）
    pub session_id: Uuid,
}

impl BoardIdentity {
    /// author/agent 列的值（单段身份字符串）。
    pub fn agent_id(&self) -> String {
        self.session_id.to_string()
    }
}

/// 频道名合法性：`[a-z0-9_-]{1,64}`（cortex mod.rs:61-67 同款）。
pub fn is_valid_channel_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// 分页 limit 规范化（默认 20 / 最大 50）。
pub fn normalize_page_limit(limit: Option<u32>) -> u32 {
    match limit {
        Some(l) if l > 0 && l <= 50 => l,
        _ => 20,
    }
}

/// 读帖 max_chars 规范化（默认 1000 / 最大 20000）。
pub fn normalize_max_chars(n: Option<u32>) -> u32 {
    match n {
        Some(n) if n > 0 && n <= 20_000 => n,
        _ => 1_000,
    }
}

/// LIKE 转义（ESCAPE '\\'）。
pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
