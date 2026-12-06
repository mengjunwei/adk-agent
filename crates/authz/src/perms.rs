//! perm_items 权限码常量（设计 §4.1 命名规范：域:动作 二段式小写下划线）。
//! V1 初批种子经 admin-cli bootstrap（Task 14）播种；`skill:manage` 起新增码
//! 按设计 §5.3"登记于迁移"由域迁移幂等播种（skill:manage 见
//! db-migration m20261206_000004_skill——迁移与 bootstrap 双播种面共存，
//! 唯一键冲突静默跳过）。此处是 Rust 侧唯一字面源。

pub const SESSION_MANAGE_ANY: &str = "session:manage_any";
pub const AUDIT_READ: &str = "audit:read";
pub const ORG_MANAGE: &str = "org:manage";
pub const TENANT_MANAGE: &str = "tenant:manage";
pub const RULES_MANAGE: &str = "rules:manage";
pub const PROVIDER_MANAGE: &str = "provider:manage";
pub const MCP_MANAGE: &str = "mcp:manage";
pub const SCHEDULER_MANAGE: &str = "scheduler:manage";
/// skill 管理面（二期 skill P2 Task 4：管理 API 五端点权限门）。
pub const SKILL_MANAGE: &str = "skill:manage";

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
    SKILL_MANAGE,
];
