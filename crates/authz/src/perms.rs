//! perm_items 权限码常量（设计 §4.1 命名规范：域:动作 二段式小写下划线）。
//! 种子播种经 admin-cli bootstrap（Task 14），此处是 Rust 侧唯一字面源。

pub const SESSION_MANAGE_ANY: &str = "session:manage_any";
pub const AUDIT_READ: &str = "audit:read";
pub const ORG_MANAGE: &str = "org:manage";
pub const TENANT_MANAGE: &str = "tenant:manage";
pub const RULES_MANAGE: &str = "rules:manage";
pub const PROVIDER_MANAGE: &str = "provider:manage";
pub const MCP_MANAGE: &str = "mcp:manage";
pub const SCHEDULER_MANAGE: &str = "scheduler:manage";

/// V1 全量清单（恒定播种；feature 关闭时该码无对应端点，设计 §1.3 连带行为矩阵）。
pub const ALL: &[&str] = &[
    SESSION_MANAGE_ANY,
    AUDIT_READ,
    ORG_MANAGE,
    TENANT_MANAGE,
    RULES_MANAGE,
    PROVIDER_MANAGE,
    MCP_MANAGE,
    SCHEDULER_MANAGE,
];
