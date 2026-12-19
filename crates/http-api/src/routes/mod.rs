//! 路由模块：端点组 A（Task 11：auth/sessions/run/uploads）+ 端点组 B
//! （Task 12：providers/models、mcp 管理、规则、审计检索、管理面、静态托管）。
pub mod audit_logs;
pub mod auth;
pub mod goals;
pub mod health;
pub mod mcp_servers;
pub mod platform;
pub mod plugins;
pub mod projects;
pub mod providers;
pub mod rules;
pub mod run;
pub mod schedules;
pub mod sessions;
pub mod sharing;
#[cfg(feature = "skill")]
pub mod skills;
pub mod static_files;
pub mod subagents;
pub mod team;
pub mod tenant;
pub mod uploads;

pub use run::RunRegistry;

/// DbErr → AppError 统一映射（auth.rs/sessions.rs 同款惯例；db-core 不提供 map_db_err）。
pub(crate) fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}
