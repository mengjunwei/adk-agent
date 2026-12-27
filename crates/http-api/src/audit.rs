//! 审计协议面兼容 re-export（item 170 期 3：协议面+实现面真身迁 `auth::audit`——
//! 上游 adk-auth 内嵌审计同形，唯一 L 层逆向边 audit→http-api 消灭）。本模块仅余
//! re-export shim：http-api 全部 call site（state.rs / audit 中间件 / 检索路由 /
//! test_support）零改动。
pub use auth::audit::{
    AuditEntry, AuditLogRow, AuditQueryFilter, AuditQueryProvider, AuditRecorder, NoopRecorder,
};
