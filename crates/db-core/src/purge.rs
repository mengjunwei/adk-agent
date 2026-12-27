//! 批量会话硬删（`delete_tenant` / `delete_account` 的 raw SQL 级联）的外部派生数据
//! 清理回调（A2）。
//!
//! 背景：`session::SessionService::purge` 走 `SessionPurgeListener`（单会话）已接入
//! native 派生行清理；但 `auth::authz::TenantTeamService::delete_tenant` 与
//! `auth::authn::AuthService::delete_account` 是**批删**路径（raw SQL 批量 `DELETE FROM
//! sessions`），绕过 `purge`，不触发 `SessionPurgeListener` → native 侧
//! `adk_native_steer_inbox` / 框架 `adk_approval_pending`/`adk_approval_decisions` /
//! `adk_native_terminal_marks` 会留孤儿行。
//!
//! 分层约束：`authz`/`authn` 不能依赖 `agent`（L2 内核），故本 trait 定义在共享层
//! `db-core`（L1，三者共同依赖、零新增依赖边），由 `server-core`（L3）在 native
//! 内核开启时注入 native 清理桥；未注入时两处批删行为与 main 完全一致。

use util::AppResult;
use uuid::Uuid;

/// 批删回调的异步返回形态（与 `session::PurgeFuture` 同款：boxed future 免
/// `async fn` in trait 的兼容性负担）。
pub type BatchPurgeFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<()>> + Send + 'a>>;

/// 批量会话硬删清理钩子（实现必须幂等、可重入）。
///
/// `sessions` = 本次批删将物理删除的 `(tenant_id, session_id)` 列表（批删前收集）。
pub trait SessionBatchPurgeListener: Send + Sync {
    /// 批删事务**开始前**调用：取消 native 非终态 run、预占终态跳过标记（不做
    /// 不可逆物理删——业务事务可能回滚）。返回 `Err` 会中止整批删除，业务侧未删、
    /// 可安全重试。
    fn before_batch_purge<'a>(&'a self, sessions: &'a [(Uuid, Uuid)]) -> BatchPurgeFuture<'a>;

    /// 批删事务**提交后**调用（会话行已物理删除）：物理清理 native 派生行。
    /// 返回 `Err` 仅由调用方记录告警，不回滚已提交的删除。
    fn after_batch_purge<'a>(&'a self, sessions: &'a [(Uuid, Uuid)]) -> BatchPurgeFuture<'a>;
}
