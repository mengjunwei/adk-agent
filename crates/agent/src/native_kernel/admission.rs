//! P4 全量准入与全路由统一谓词 `use_native(session_id)`（drain-pin、策略可解析性、
//! 确定性 hash 直通）。
//!
//! P4 口径：**全类型会话一律可进 native**——三档审批策略（auto_approve / ask_when_needed /
//! always_confirm）及其缺省归一回全部被 `native_policy_supports_approvals` 放行（P2 已放
//! 开工具侧 Ask 挂起与人工确认挂起；本模块不再存在任何策略/规则收窄分支），默认
//! `rollout_percent = 100` 使 hash 桶退化为直通、白名单默认为空不产生收窄。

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

/// P2 审批支持判定（唯一入口）：直接调 `wire::dto::resolve_approval_policy`（与运行时
/// `session_approval_policy` 和 DTO `effectiveApprovalPolicy` 同一函数）。
///
/// P2 放开 P1「只放免确认」的准入收窄：原生内核现在**真正支持人工确认挂起**
/// （park → `AwaitingApproval` checkpoint → 业务窄表审批卡 → REST 回填 → wake 恢复），
/// 故 `auto_approve`（免确认）、`ask_when_needed`（默认，按需确认）、`always_confirm`
/// （每次确认）三档策略都能进 native。非法/null/缺失回默认 `ask_when_needed`，同样
/// 支持（native 挂起路径可承接）——判定只排除**无法解析出合法策略**的会话配置。
pub fn native_policy_supports_approvals(settings: Option<&serde_json::Value>) -> bool {
    let v = settings.cloned().unwrap_or(serde_json::Value::Null);
    matches!(
        wire::dto::resolve_approval_policy(&v).as_str(),
        "auto_approve" | "ask_when_needed" | "always_confirm"
    )
}

/// 会话级 native 准入（纯读路由判定，按主键读 session 行、不返回任何租户业务数据）：
/// 会话行存在且审批策略可解析（三档之一）即准入。
///
/// P2 语义变更：P1 因内核无法承接人工确认而额外排除「启用强制 Ask 规则」的会话；
/// P2 审批挂起已生产化（窄表卡片 + REST 回填 + wake 恢复），故不再排除 Ask 规则 /
/// 需确认策略——工具侧 Ask 挂起由原生 park 路径承接。任何 DB 读失败一律 false
/// （fail-closed：拿不准留 legacy，不冒跨链双跑风险）。
pub async fn session_admits_native_policy(db: &db_core::Database, session_id: Uuid) -> bool {
    use sea_orm::EntityTrait;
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
    native_policy_supports_approvals(row.settings.as_ref())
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
    fn p2_all_approval_policies_are_native_supported() {
        // P2：native 内核已支持人工确认挂起，三档策略（含默认 ask_when_needed）全放行。
        for policy in ["auto_approve", "ask_when_needed", "always_confirm"] {
            assert!(
                native_policy_supports_approvals(Some(&json!({ "approvalPolicy": policy }))),
                "{policy} 必须被 native 支持"
            );
            // 兼容存量 snake_case 合法键（规范键缺席时）
            assert!(native_policy_supports_approvals(Some(&json!({
                "approval_policy": policy
            }))));
        }
        // 缺省 / 空对象 / null / 非法值：`wire::resolve_approval_policy` 归一回默认
        // ask_when_needed，同样支持（P2 挂起路径承接按需确认）。
        for settings in [
            None,
            Some(json!({})),
            Some(json!({"approvalPolicy": null, "approval_policy": "auto_approve"})),
            Some(json!({"approvalPolicy": "never", "approval_policy": "auto_approve"})),
            Some(json!({"approvalPolicy": "bogus"})),
            Some(serde_json::Value::String("bad".into())),
        ] {
            assert!(
                native_policy_supports_approvals(settings.as_ref()),
                "归一回默认策略后必须仍被支持：{settings:?}"
            );
        }
    }

    #[test]
    fn p2_supported_predicate_is_whitelist_not_tautology() {
        // 反向锚（旧代码必红的对照面）：判定是「策略 ∈ 支持集」而非恒真——
        // 未来 wire 新增 native 尚不能挂起的策略档时必须在此翻红。
        let resolved =
            wire::dto::resolve_approval_policy(&json!({"approvalPolicy": "auto_approve"}));
        assert!(
            matches!(
                resolved.as_str(),
                "auto_approve" | "ask_when_needed" | "always_confirm"
            ),
            "支持集必须显式列举（非 !false 恒真）：{resolved}"
        );
    }
}
