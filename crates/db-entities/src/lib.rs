//! 全部表的 SeaORM 实体（设计 §2.2；13 条全库规范逐条落注释）。
//! 规范速查：1 主键 UUIDv7 应用层生成（复合主键例外）｜2 全 FK + 豁免两类｜
//! 3 *_id 一律 16 字节二进制｜4 显式 tenant_id + TenantScope 网关｜5 枚举 SMALLINT+CHECK｜
//! 6 时间 UTC 应用层生成｜7 JSON 仅无结构字段、唯一索引用 digest｜8 大块外置 64KB｜
//! 9 回放增量游标｜10 分区（session_events 按 session_id、audit_logs 按月）｜
//! 11 迁移三库矩阵｜12 nullable-unique 三库通吃｜13 租户内唯一以 tenant_id 前导。
pub mod api_tokens;
pub mod approval_pending;
pub mod approval_rules;
pub mod attachments;
pub mod audit_logs;
pub mod board;
pub mod goals;
pub mod grants;
pub mod llm_models;
pub mod llm_providers;
pub mod mcp_servers;
pub mod nodes;
pub mod org_unit_members;
pub mod org_units;
pub mod perm_items;
pub mod role_permissions;
pub mod roles;
pub mod session_assignments;
pub mod session_events;
pub mod sessions;
pub mod shell_rules;
pub mod skills;
pub mod team_members;
pub mod teams;
pub mod tenant_members;
pub mod tenants;
pub mod user_identities;
pub mod user_roles;
pub mod users;

/// 测试夹具（feature "test-support"）：组织父行的最小插入，见模块文档。
#[cfg(feature = "test-support")]
pub mod fixtures;

// 说明：各实体模块均导出同名 Model/Entity/Column/ActiveModel，glob prelude 会触发
// ambiguous_glob_reexports（rustc 硬错误），故不提供统一 prelude；使用方按
// `db_entities::sessions::Model` 全限定路径引用（SeaORM 标准形态）。
