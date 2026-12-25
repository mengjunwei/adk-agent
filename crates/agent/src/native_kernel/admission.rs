//! P1 灰度准入与全路由统一谓词 `use_native(session_id)`（drain-pin、免确认策略、
//! 团队强制 Ask 规则排除）与 legacy 侧反向跨队列启动栅栏（H-1）。

use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use adk_core::RunFilter;
use adk_core::RunState;
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::deps::SessionStartCrossGuard;
use crate::durable::ATTENDED_QUEUE as LEGACY_ATTENDED_QUEUE;

use super::{DynRunStore, NativeKernelConfig, SteerInboxStore};

/// 免确认策略判定（唯一入口）：直接调 `wire::dto::resolve_approval_policy`（与运行时
/// `session_approval_policy` 和 DTO `effectiveApprovalPolicy` 同一函数）。
/// 本仓免确认枚举字面值是 `"auto_approve"`（等价 Never）；`ask_when_needed`（默认）、
/// `always_confirm`、缺失/非法/null 一律回默认 ask_when_needed → 返回 false（留 legacy）。
pub fn native_policy_allows_no_confirm(settings: Option<&serde_json::Value>) -> bool {
    let Some(v) = settings.filter(|v| v.is_object()) else {
        return false;
    };
    wire::dto::resolve_approval_policy(v) == "auto_approve"
}

/// 会话级免确认准入（纯读路由判定，按主键读 session 行、不返回任何租户业务数据）：
/// 1) `resolve_approval_policy(settings)` 为 `auto_approve`；
/// 2) 不存在对本会话生效的启用强制 Ask 规则（`shell_rules` `action = 1`（`ACTION_ASK`，
///    `crates/approval/src/lib.rs:48`）`enabled = true` 且 `team_id` 为空（租户全域）或
///    等于会话 `team_id`）。任何 DB 读失败/解析失败一律 false（宁可留 legacy 不冒确认风险）。
pub async fn session_admits_native_policy(db: &db_core::Database, session_id: Uuid) -> bool {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let row = match db_entities::sessions::Entity::find_by_id(session_id)
        .one(db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(session_id = %session_id, error = %e, "native 准入读取会话策略失败，留 legacy");
            return false;
        }
    };
    if !native_policy_allows_no_confirm(row.settings.as_ref()) {
        return false;
    }
    let ask_rules = db_entities::shell_rules::Entity::find()
        .filter(db_entities::shell_rules::Column::TenantId.eq(row.tenant_id))
        .filter(db_entities::shell_rules::Column::Enabled.eq(true))
        .filter(db_entities::shell_rules::Column::Action.eq(1_i16))
        .all(db.conn())
        .await;
    match ask_rules {
        Ok(rows) => {
            let applicable = rows
                .iter()
                .any(|r| r.team_id.is_none() || r.team_id == Some(row.team_id));
            !applicable
        }
        Err(e) => {
            tracing::warn!(session_id = %session_id, error = %e, "native 准入读取 Ask 规则失败，留 legacy");
            false
        }
    }
}

#[async_trait::async_trait]
pub trait NativeRoutePredicate: Send + Sync {
    async fn use_native(&self, session_id: Uuid) -> bool;
}

/// 全路由统一判定门（无会话级缓存，杜绝开关切换时 TTL 缓存引起的读链漂移）：
/// `use_native = native 队列有该 session 非终态行（drain-pin） || (enabled && (whitelist || hash) && policy/rules 准入)`。
pub struct NativeAdmissionGate {
    enabled: AtomicBool,
    rollout_percent: AtomicU8,
    whitelist: RwLock<Vec<Uuid>>,
    db: db_core::Database,
    native_runs: DynRunStore,
    native_queue: String,
    steer: RwLock<Option<SteerInboxStore>>,
}

impl std::fmt::Debug for NativeAdmissionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeAdmissionGate")
            .field("queue", &self.native_queue)
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .field(
                "rollout_percent",
                &self.rollout_percent.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl NativeAdmissionGate {
    pub fn new(
        config: &NativeKernelConfig,
        db: db_core::Database,
        native_runs: DynRunStore,
    ) -> Self {
        Self {
            enabled: AtomicBool::new(config.enabled),
            rollout_percent: AtomicU8::new(config.rollout_percent.min(100)),
            whitelist: RwLock::new(config.whitelist.clone()),
            db,
            native_runs,
            native_queue: config.queue.clone(),
            steer: RwLock::new(None),
        }
    }

    /// M-P1-1：接入共享 steer/标记存储后，`use_native` 的 drain-pin 在「上一 run 已终态但
    /// 终态 transcript 行与终态帧尚未发布完成」窗口内继续保持 native，不提前切回 legacy。
    pub fn with_steer_store(self, steer: SteerInboxStore) -> Self {
        *self
            .steer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(steer);
        self
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 只调新会话命中率；drain-pin 会话由非终态查询钉住不受影响。
    pub fn set_rollout_percent(&self, percent: u8) {
        self.rollout_percent
            .store(percent.min(100), Ordering::SeqCst);
    }

    pub fn set_whitelist(&self, list: Vec<Uuid>) {
        let mut g = self
            .whitelist
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *g = list;
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    async fn native_non_terminal(&self, session_id: Uuid) -> adk_core::Result<bool> {
        let list = self
            .native_runs
            .list(
                RunFilter::default()
                    .queue(&self.native_queue)
                    .session_id(session_id.to_string())
                    .states([RunState::Queued, RunState::Running, RunState::Waiting])
                    .limit(1),
            )
            .await?;
        Ok(!list.is_empty())
    }

    pub async fn use_native(&self, session_id: Uuid) -> bool {
        // ① drain-pin 最高优先：即使 enabled/rollout 被调 0，存量 native 非终态会话仍走 native。
        match self.native_non_terminal(session_id).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(e) => {
                // native 存储读失败时不冒险切去 legacy 并发写：开关开着就保守留 native
                //（后续 submit 会因存储错明确失败而非 legacy 双执行）。
                tracing::warn!(session_id = %session_id, error = %e.message, "native 非终态查询失败，保守留 native 链路");
                return self.enabled.load(Ordering::SeqCst);
            }
        }
        // M-P1-1：终态行/帧发射中过渡窗口同样钉在 native（完成标记写入后才解除）。
        let steer_opt = self.steer.read().ok().and_then(|g| g.clone());
        if let Some(steer) = steer_opt
            && matches!(
                super::node::pending_terminal_biz_with_grace(
                    &steer,
                    &self.native_queue,
                    session_id,
                )
                .await,
                Ok(Some(_))
            )
        {
            return true;
        }
        // ② 新会话准入：开关 + 白名单/确定性 hash。
        if !self.enabled.load(Ordering::SeqCst) {
            return false;
        }
        let in_whitelist = self
            .whitelist
            .read()
            .map(|w| w.contains(&session_id))
            .unwrap_or(false);
        let rollout = self.rollout_percent.load(Ordering::Relaxed);
        let digest = Sha256::digest(session_id.as_bytes());
        let bucket = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 100;
        let hash_hit = rollout >= 100 || (rollout > 0 && bucket < u32::from(rollout));
        if !(in_whitelist || hash_hit) {
            return false;
        }
        // ③ 生效免确认策略 + 无团队强制 Ask 规则。
        session_admits_native_policy(&self.db, session_id).await
    }
}

#[async_trait::async_trait]
impl NativeRoutePredicate for NativeAdmissionGate {
    async fn use_native(&self, session_id: Uuid) -> bool {
        self.use_native(session_id).await
    }
}

/// legacy `AgentService::run` 在取得会话 guard 后调用的反向栅栏（`AgentDeps.native_cross_guard`）。
pub struct NativeLegacyCrossGuard {
    native_runs: DynRunStore,
    native_queue: String,
}

impl NativeLegacyCrossGuard {
    pub fn new(native_runs: DynRunStore, native_queue: impl Into<String>) -> Self {
        Self {
            native_runs,
            native_queue: native_queue.into(),
        }
    }
}

#[async_trait::async_trait]
impl SessionStartCrossGuard for NativeLegacyCrossGuard {
    async fn check_legacy_can_start(&self, session_id: Uuid) -> AppResult<()> {
        let rows = self
            .native_runs
            .list(
                RunFilter::default()
                    .queue(&self.native_queue)
                    .session_id(session_id.to_string())
                    .states([RunState::Queued, RunState::Running, RunState::Waiting])
                    .limit(1),
            )
            .await
            .map_err(|e| AppError::Database(format!("native 跨链栅栏查询失败：{e}")))?;
        if !rows.is_empty() {
            return Err(AppError::Conflict(
                "会话在 native 队列存在未完结 run（跨链互斥栅栏）".into(),
            ));
        }
        Ok(())
    }
}

/// 供 native submit 在会话准入锁内查 legacy `attended` 非终态行。
pub(crate) async fn legacy_attended_non_terminal(
    runs: &DynRunStore,
    tenant_id: Uuid,
    session_id: Uuid,
) -> AppResult<bool> {
    let rows = runs
        .list(
            RunFilter::default()
                .queue(LEGACY_ATTENDED_QUEUE)
                .app_name(tenant_id.to_string())
                .session_id(session_id.to_string())
                .states([RunState::Queued, RunState::Running, RunState::Waiting])
                .limit(1),
        )
        .await
        .map_err(|e| AppError::Database(format!("查询 legacy attended 非终态行失败：{e}")))?;
    Ok(!rows.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_only_explicit_auto_approve_is_no_confirm() {
        assert!(native_policy_allows_no_confirm(Some(
            &json!({"approvalPolicy": "auto_approve"})
        )));
        // 兼容存量 snake_case 合法键（规范键缺席时）
        assert!(native_policy_allows_no_confirm(Some(
            &json!({"approval_policy": "auto_approve"})
        )));
        // 规范键 null/非法值不得穿透到 snake_case（wire::resolve_approval_policy 契约）
        assert!(!native_policy_allows_no_confirm(Some(&json!({
            "approvalPolicy": null, "approval_policy": "auto_approve"
        }))));
        assert!(!native_policy_allows_no_confirm(Some(&json!({
            "approvalPolicy": "never", "approval_policy": "auto_approve"
        }))));
        // 本仓三档枚举：默认 ask_when_needed 与 always_confirm 均不属免确认
        assert!(!native_policy_allows_no_confirm(Some(
            &json!({"approvalPolicy": "ask_when_needed"})
        )));
        assert!(!native_policy_allows_no_confirm(Some(
            &json!({"approvalPolicy": "always_confirm"})
        )));
        assert!(!native_policy_allows_no_confirm(Some(&json!({}))));
        assert!(!native_policy_allows_no_confirm(Some(
            &json!({"approvalPolicy": "bogus"})
        )));
        assert!(!native_policy_allows_no_confirm(None));
        assert!(!native_policy_allows_no_confirm(Some(
            &serde_json::Value::String("bad".into())
        )));
    }
}
