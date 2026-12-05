//! 路由模块：端点组 A（Task 11：auth/sessions/run/uploads）；oidc 回调路由于 Task 12 注册。
pub mod auth;
pub mod health;
pub mod run;
pub mod sessions;
pub mod uploads;

pub use run::RunRegistry;
