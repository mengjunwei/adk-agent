//! 决定面统一测试（goal P2 Task 1）：窄决定文本载体（`Approve { answer }`）与
//! 双视图联动桥（REST 窄决定镜像 adk 视图）。
//!
//! 缺口实证语义（计划上游契约快照 ⑤）：REST 窄决定只写窄视图时，恢复扫描
//! `has_decision` 对 adk 视图已登记 pending 的指纹恒 false（"decide 清 pending"
//! 的 trait 语义只作用于窄侧，adk 视图 pending 残留）→ 恢复轮永不重派——停靠轮
//! 卡死。镜像桥修复后本套件语义锁定：REST 决定后恢复扫描命中（真阳性）、
//! answer/Deny reason 经 `ToolApproval.message` 承载、纯桥接登记形态不误镜像。
//!
//! 夹具沿 approval_test.rs 惯例：临时文件 SQLite DSN（db-core 读写双池）+ 全表
//! 迁移 + 内存等待表；断言全 panic! 形态（clippy unwrap_used deny）。
use adk_core::{ApprovalScope, ApprovalStore as AdkStore, ToolApproval, ToolConfirmationRequest};
use approval::ApprovalGateImpl;
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（approval_test.rs 同款：UUID 命名防并行互踩）。
async fn setup() -> (ApprovalGateImpl, Uuid, Uuid) {
    let file = std::env::temp_dir().join(format!("adk-decision-{}.db", Uuid::now_v7().simple()));
    // Windows 反斜杠路径会破坏 sqlite URL 解析，统一转正斜杠并以 sqlite:/// 引导绝对路径
    let dsn = format!(
        "sqlite:///{path}?mode=rwc",
        path = file.to_string_lossy().replace('\\', "/")
    );
    let db = db_core::Database::connect(&config::DatabaseSection {
        backend: "sqlite".into(),
        dsn,
    })
    .await
    .unwrap_or_else(|e| panic!("连接失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let tenant = Uuid::now_v7();
    (ApprovalGateImpl::new(db, tenant), tenant, Uuid::now_v7())
}

/// 双视图 scope（装配口径：app_name=tenant UUID 字符串、session_id=会话 UUID 字符串）。
fn scope_of(tenant: Uuid, session: Uuid) -> ApprovalScope {
    ApprovalScope::new(tenant.to_string(), "owner", session.to_string())
}

/// 窄等待项样本（契约 C 的 ApprovalRequest；call_id 与 adk 侧同键——镜像反查锚点）。
fn pending_req(tenant: Uuid, session: Uuid, call_id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: Uuid::now_v7(),
        tenant_id: tenant,
        owner_user_id: Uuid::now_v7(),
        session_id: session,
        run_id: "run-1".into(),
        function_call_id: call_id.into(),
        tool: "bash".into(),
        preview: "cargo build".into(),
        created_at: chrono::Utc::now(),
    }
}

/// adk 确认请求样本（function_call_id 与窄登记同键——框架 held call 的真实形态）。
fn adk_call(call_id: &str) -> ToolConfirmationRequest {
    ToolConfirmationRequest::new("bash", serde_json::json!({"cmd": "cargo build"}))
        .with_function_call_id(call_id)
}

/// 双视图登记辅助：adk pending（governed hold 形态——框架 `record_held_call` 写入）
/// + 窄 pending（翻译层/工具登记）同键共存。
async fn seed_both_views(
    gate: &ApprovalGateImpl,
    tenant: Uuid,
    session: Uuid,
    call_id: &str,
) -> (ApprovalScope, String) {
    let scope = scope_of(tenant, session);
    let call = adk_call(call_id);
    let fingerprint = call.fingerprint();
    AdkStore::record_pending(gate, &scope, &call)
        .await
        .unwrap_or_else(|e| panic!("adk pending 登记失败: {e}"));
    ApprovalStore::record_pending(gate, pending_req(tenant, session, call_id))
        .await
        .ok()
        .unwrap_or_else(|| panic!("窄 pending 登记失败"));
    (scope, fingerprint)
}

/// 缺口验证性测试（计划 Task 1 Step 1 原形态为假阳性实证——现状红；镜像桥修复
/// 红转绿后语义锁定为全链断言：REST 决定后恢复扫描命中）。
///
/// 全链形态：adk pending（governed hold 登记）+ 窄 pending 同 call_id 共存 → 窄
/// `decide_by_call` 回填决定 → 恢复扫描视角 `has_decision` 命中（真阳性）→ 重派
/// held call 后 governed path `take_approval` 可取。修复前缺口：窄决定只写窄视图，
/// adk pending 残留 → `has_decision` false → 恢复轮永不重派（停靠轮卡死）。
#[tokio::test]
async fn narrow_decide_only_leaves_resume_scan_false_positive() {
    let (gate, tenant, session) = setup().await;
    let (scope, fingerprint) = seed_both_views(&gate, tenant, session, "call-gap").await;
    let hit = ApprovalStore::decide_by_call(
        &gate,
        "call-gap",
        ApprovalDecision::Approve {
            answer: Some("周三下午".into()),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("窄回填失败"));
    assert!(hit, "窄回填成功");
    // 恢复扫描视角（confirmation_decision_available → has_decision）：决定已入
    // adk 视图，恢复轮命中重派
    let has = AdkStore::has_decision(&gate, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("has_decision 查询失败: {e}"));
    assert!(has, "REST 决定后恢复扫描命中（双视图联动桥语义锁定）");
    // decide 清 pending 的 trait 语义两视图一致：镜像桥同步清 adk pending
    let leftover = gate
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("adk pending 列举失败: {e}"));
    assert!(
        leftover.is_empty(),
        "镜像桥同步清 adk pending，实际残留 {leftover:?}"
    );
}

/// 镜像联动全量断言：窄 decide_by_call（携带 answer 文本）→ 窄 take_decision 取走
/// 一致 + adk take_approval 命中完整 `ToolApproval { Approve, message }` +
/// adk pending 清空（消费一次即取走）。
#[tokio::test]
async fn narrow_decide_mirrors_to_adk_view_with_message() {
    let (gate, tenant, session) = setup().await;
    let (scope, fingerprint) = seed_both_views(&gate, tenant, session, "call-mirror").await;
    let hit = ApprovalStore::decide_by_call(
        &gate,
        "call-mirror",
        ApprovalDecision::Approve {
            answer: Some("周三下午".into()),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("窄回填失败"));
    assert!(hit, "窄回填成功");
    // 窄视图取走一致（ask_user 工具重入消费路径——文本经窄决定承载）
    let narrow = ApprovalStore::take_decision(&gate, "call-mirror")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(
            narrow,
            Some(ApprovalDecision::Approve { answer: Some(ref a) }) if a == "周三下午"
        ),
        "窄决定携带答案文本，实际 {narrow:?}"
    );
    // adk 视图命中完整 ToolApproval（message 承载 answer——governed path 放行依据）
    let approval = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    match approval {
        Some(a) => {
            assert!(
                matches!(a.decision, adk_core::ToolConfirmationDecision::Approve),
                "adk 决定为批准，实际 {:?}",
                a.decision
            );
            assert!(
                a.message.as_deref() == Some("周三下午"),
                "answer 经 ToolApproval.message 承载，实际 {:?}",
                a.message
            );
        }
        None => panic!("镜像决定应命中 take_approval"),
    }
    // 决定消费一次即取走
    let second = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    assert!(second.is_none(), "决定取走即消费");
}

/// 纯桥接登记形态：只有窄 pending（ask_user 工具内 hold 首登记，adk 视图无此
/// hold）→ 窄决定只写窄视图，不误镜像（不 panic 不误写 adk 视图）。
#[tokio::test]
async fn narrow_decide_without_adk_pending_no_mirroring() {
    let (gate, tenant, session) = setup().await;
    let scope = scope_of(tenant, session);
    let call = adk_call("call-bridge");
    ApprovalStore::record_pending(&gate, pending_req(tenant, session, "call-bridge"))
        .await
        .ok()
        .unwrap_or_else(|| panic!("窄 pending 登记失败"));
    let hit = ApprovalStore::decide_by_call(
        &gate,
        "call-bridge",
        ApprovalDecision::Approve {
            answer: Some("纯桥接文本".into()),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("窄回填失败"));
    assert!(hit, "窄回填成功");
    // adk 视图零写入：无 pending、无决定可取（反查未命中只写窄视图）
    let adk_pending = gate
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("adk pending 列举失败: {e}"));
    assert!(adk_pending.is_empty(), "纯桥接形态不误写 adk pending");
    let mirrored = AdkStore::take_approval(&gate, &scope, &call.fingerprint())
        .await
        .ok()
        .flatten();
    assert!(mirrored.is_none(), "反查未命中不误镜像决定");
    // 窄视图决定仍在（ask_user 工具重入经窄视图消费）
    let narrow = ApprovalStore::take_decision(&gate, "call-bridge")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(
            narrow,
            Some(ApprovalDecision::Approve { answer: Some(ref a) }) if a == "纯桥接文本"
        ),
        "窄视图决定原样保留，实际 {narrow:?}"
    );
}

/// 幂等锁定：同 call_id 二次 decide → 窄 false（已决）+ adk 视图无残留 pending，
/// 镜像决定只保留首次写入（二次回填不覆盖、不重复镜像）。
#[tokio::test]
async fn repeat_decide_idempotent_both_views() {
    let (gate, tenant, session) = setup().await;
    let (scope, fingerprint) = seed_both_views(&gate, tenant, session, "call-repeat").await;
    let first = ApprovalStore::decide_by_call(
        &gate,
        "call-repeat",
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("首次回填失败"));
    assert!(first, "首次回填成功");
    let second = ApprovalStore::decide_by_call(
        &gate,
        "call-repeat",
        ApprovalDecision::Approve {
            answer: Some("迟到文本".into()),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("二次回填失败"));
    assert!(!second, "同 call_id 二次 decide 落 false（已决）");
    // adk 视图无残留 pending；镜像决定只有首次一条
    let adk_pending = gate
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("adk pending 列举失败: {e}"));
    assert!(adk_pending.is_empty(), "adk pending 无残留");
    let approval = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    match approval {
        Some(a) => {
            assert!(
                a.message.is_none(),
                "二次回填不覆盖镜像决定（首次 answer=None），实际 {:?}",
                a.message
            );
        }
        None => panic!("首次镜像决定应命中"),
    }
    let third = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    assert!(third.is_none(), "镜像决定只保留一条");
}

/// take_approval override 回归预防：adk decide 直存完整
/// `ToolApproval::approve().with_message(...)` → take_approval 返回含 message
/// （默认 wrap take_decision 丢 message 的分叉预防）；take_decision 仍回裸决定。
#[tokio::test]
async fn take_approval_override_preserves_message() {
    let (gate, _tenant, _session) = setup().await;
    let scope = ApprovalScope::new("app", "u-1", "s-override");
    let call = adk_call("call-override");
    let fingerprint = call.fingerprint();
    AdkStore::decide(
        &gate,
        &scope,
        &fingerprint,
        ToolApproval::approve().with_message("approver note"),
    )
    .await
    .unwrap_or_else(|e| panic!("adk decide 失败: {e}"));
    // take_decision 消费语义不变：回裸决定
    let bare = AdkStore::take_decision(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    assert!(
        matches!(bare, Some(adk_core::ToolConfirmationDecision::Approve)),
        "take_decision 回裸决定，实际 {bare:?}"
    );
    // 再存一次，take_approval 返回完整 ToolApproval（含 message）
    AdkStore::decide(
        &gate,
        &scope,
        &fingerprint,
        ToolApproval::approve().with_message("approver note"),
    )
    .await
    .unwrap_or_else(|e| panic!("adk decide 失败: {e}"));
    let full = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    match full {
        Some(a) => {
            assert!(
                a.message.as_deref() == Some("approver note"),
                "take_approval 保留 message，实际 {:?}",
                a.message
            );
        }
        None => panic!("take_approval 应命中存储决定"),
    }
}

/// Deny 原因透传：窄 `Deny { reason }` 镜像为 `ToolApproval::deny().with_message(reason)`
/// （adk 侧拒绝原因经 message 承载——模型可见）。
#[tokio::test]
async fn deny_carries_reason_via_message() {
    let (gate, tenant, session) = setup().await;
    let (scope, fingerprint) = seed_both_views(&gate, tenant, session, "call-deny").await;
    let hit = ApprovalStore::decide_by_call(
        &gate,
        "call-deny",
        ApprovalDecision::Deny {
            reason: "危险命令".into(),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("窄回填失败"));
    assert!(hit, "窄回填成功");
    let approval = AdkStore::take_approval(&gate, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    match approval {
        Some(a) => {
            assert!(
                matches!(a.decision, adk_core::ToolConfirmationDecision::Deny),
                "adk 决定为拒绝，实际 {:?}",
                a.decision
            );
            assert!(
                a.message.as_deref() == Some("危险命令"),
                "Deny reason 经 message 承载，实际 {:?}",
                a.message
            );
        }
        None => panic!("镜像决定应命中 take_approval"),
    }
    // 窄视图 Deny 原样取走
    let narrow = ApprovalStore::take_decision(&gate, "call-deny")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(narrow, Some(ApprovalDecision::Deny { ref reason }) if reason == "危险命令"),
        "窄决定 Deny 原样保留，实际 {narrow:?}"
    );
}
