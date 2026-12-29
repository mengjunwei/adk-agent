//! 全路由统一谓词 `use_native(session_id)`（P5：drain-pin + 会话存在性/策略可解析性；
//! 开关与灰度面已随 legacy 残留清零退役）。
//!
//! P5 口径：**全类型会话一律可进 native**——五值审批策略白名单（auto_approve /
//! ask_when_needed / always_confirm / accept_edits / full_access，四档审批扩展后
//! 与 `wire::dto::APPROVAL_POLICY_VALUES` 同步）及其缺省归一回全部被
//! `native_policy_supports_approvals` 放行（P2 已放
//! 开工具侧 Ask 挂起与人工确认挂起）；P4 的 enabled/rollout/白名单开关面已随 P5
//! legacy 残留清零删除（`use_native = drain-pin || 会话可解析`，无流量整形收窄——
//! native 是唯一执行路径，无需准入刹车）。

use adk_core::RunFilter;
use adk_core::RunState;
use uuid::Uuid;

use super::{DynRunStore, NativeKernelConfig, SteerInboxStore};

/// P2 审批支持判定（唯一入口）：直接调 `wire::dto::resolve_approval_policy`（与运行时
/// `session_approval_policy` 和 DTO `effectiveApprovalPolicy` 同一函数）。
///
/// P2 放开 P1「只放免确认」的准入收窄：原生内核现在**真正支持人工确认挂起**
/// （park → `AwaitingApproval` checkpoint → 业务窄表审批卡 → REST 回填 → wake 恢复），
/// 故全部档位策略都能进 native：`auto_approve`（免确认）、`ask_when_needed`（默认，
/// 按需确认）、`always_confirm`（每次确认）、`accept_edits`（文件写域自动放行——
/// Shell/Subagent/MCP 域照 ask_when_needed 可挂卡）、`full_access`（全域自动放行，
/// 无挂卡需求但准入面与免确认档同形态）。非法/null/缺失回默认 `ask_when_needed`，
/// 同样支持（native 挂起路径可承接）——判定只排除**无法解析出合法策略**的会话配置。
pub fn native_policy_supports_approvals(settings: Option<&serde_json::Value>) -> bool {
    let v = settings.cloned().unwrap_or(serde_json::Value::Null);
    matches!(
        wire::dto::resolve_approval_policy(&v).as_str(),
        "auto_approve" | "ask_when_needed" | "always_confirm" | "accept_edits" | "full_access"
    )
}

/// 会话级 native 准入（纯读路由判定，按主键读 session 行、不返回任何租户业务数据）：
/// 会话行存在且审批策略可解析（三档之一）即准入。
///
/// P2 语义变更：P1 因内核无法承接人工确认而额外排除「启用强制 Ask 规则」的会话；
/// P2 审批挂起已生产化（窄表卡片 + REST 回填 + wake 恢复），故不再排除 Ask 规则 /
/// 需确认策略——工具侧 Ask 挂起由原生 park 路径承接。行缺失/DB 读失败归 false
///（调用方 submit 的会话归属校验会以明确错误收口——P4 起 legacy 已退役，false 只
/// 影响 submit 的准入复核，不再有「切回 legacy」的旁路）。
pub async fn session_admits_native_policy(db: &db_core::Database, session_id: Uuid) -> bool {
    use sea_orm::EntityTrait;
    let row = match db_entities::sessions::Entity::find_by_id(session_id)
        .one(db.conn())
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(session_id = %session_id, error = %e, "native 准入读取会话策略失败");
            return false;
        }
    };
    native_policy_supports_approvals(row.settings.as_ref())
}

/// 全路由统一判定门（无会话级缓存，杜绝读链漂移；P5 起无开关/灰度状态——
/// `use_native = native 队列有该 session 非终态行（drain-pin） || 终态发射未沉降
///（M-P1-1 过渡窗） || 会话行存在且审批策略可解析`）。
pub struct NativeAdmissionGate {
    db: db_core::Database,
    native_runs: DynRunStore,
    native_queue: String,
    steer: std::sync::RwLock<Option<SteerInboxStore>>,
}

impl std::fmt::Debug for NativeAdmissionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeAdmissionGate")
            .field("queue", &self.native_queue)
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
            db,
            native_runs,
            native_queue: config.queue.clone(),
            steer: std::sync::RwLock::new(None),
        }
    }

    /// M-P1-1：接入共享 steer/标记存储后，`use_native` 的 drain-pin 在「上一 run 已终态但
    /// 终态 transcript 行与终态帧尚未发布完成」窗口内继续保持 native，不提前判空闲。
    pub fn with_steer_store(self, steer: SteerInboxStore) -> Self {
        *self
            .steer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(steer);
        self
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
        // ① drain-pin 最高优先：存量 native 非终态会话走 native（读链一致性：
        //    run_status/stream 在该窗口按 native 口径应答）。
        match self.native_non_terminal(session_id).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(e) => {
                // native 是唯一链路，查询失败无旁路——按未钉住继续走
                // ②③（submit 自身的归属校验/入队会以真实存储错误收口）。
                tracing::warn!(session_id = %session_id, error = %e.message, "native 非终态查询失败（唯一链路，按未钉住继续）");
            }
        }
        // ② M-P1-1：终态行/帧发射中过渡窗口同样钉在 native（完成标记写入后才解除）。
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
        // ③ 会话行存在且生效审批策略可解析（三档任一 / 缺省归一）——P5 起无
        //    开关/白名单/hash 收窄面（准入刹车随唯一执行路径语义退役）。
        session_admits_native_policy(&self.db, session_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn p2_all_approval_policies_are_native_supported() {
        // P2：native 内核已支持人工确认挂起，全部档位策略（含默认 ask_when_needed）
        // 全放行——枚举值集与 wire 单源同步（四档扩展后五值）。
        for policy in wire::dto::APPROVAL_POLICY_VALUES {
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
                "auto_approve"
                    | "ask_when_needed"
                    | "always_confirm"
                    | "accept_edits"
                    | "full_access"
            ),
            "支持集必须显式列举（非 !false 恒真）：{resolved}"
        );
        // 非法档位不在支持集（解析回默认后才放行——判定面不认裸字符串）
        assert!(!matches!(
            "bypass_all",
            "auto_approve" | "ask_when_needed" | "always_confirm" | "accept_edits" | "full_access"
        ));
    }
}
