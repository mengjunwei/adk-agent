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
    (ApprovalGateImpl::new(db), tenant, Uuid::now_v7())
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

// ---------------------------------------------------------------------------
// NEW-1 跨节点决定收养（WSL 第三轮差分实验同款回归锁）：决定在非执行节点
// 回填——两个独立 ApprovalGateImpl 实例共享同一 DB、各自持有进程内宽视图
// （集群双节点内存分裂的最小同构形态）。修复前：执行节点恢复扫描
// `has_decision` 对残留 pending 恒 false → 恢复轮永不重派，静默普通续轮；
// 修复后：恢复扫描经窄表（共享 DB）跨节点事实源报 true → 重派 → 窄消费 +
// 宽视图/收件箱消费侧收口。
// ---------------------------------------------------------------------------

/// 跨节点夹具：同一 DB、两个独立 gate 实例（各自 Tables——进程内宽视图分裂态）。
async fn setup_cross_node() -> (ApprovalGateImpl, ApprovalGateImpl, Uuid, Uuid) {
    let file = std::env::temp_dir().join(format!("adk-xnode-{}.db", Uuid::now_v7().simple()));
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
    let gate_a = ApprovalGateImpl::new(db.clone());
    // 执行节点装配原生收件箱服务（submit_inbox 提交面；无 durable run store——
    // 恢复由调用方显式触发，与单元锁口径一致）
    gate_a
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("原生服务装配失败: {e}"));
    let gate_b = ApprovalGateImpl::new(db);
    (gate_a, gate_b, Uuid::now_v7(), Uuid::now_v7())
}

/// 执行节点停靠登记三面齐写（hold_or_take_decision 停靠形态的最小直构）：
/// 窄 pending（REST 回填寻址事实源）+ 宽 pending（恢复扫描键）+ 原生收件箱
/// 请求（decide_native 主路径寻址面）。返回 (scope, fingerprint)。
async fn dock_on_executing_node(
    gate: &ApprovalGateImpl,
    tenant: Uuid,
    session: Uuid,
    call_id: &str,
) -> (ApprovalScope, String) {
    let scope = ApprovalScope::new(tenant.to_string(), "owner", session.to_string());
    let call = adk_call(call_id);
    let fingerprint = call.fingerprint();
    AdkStore::record_pending(gate, &scope, &call)
        .await
        .unwrap_or_else(|e| panic!("宽 pending 登记失败: {e}"));
    ApprovalStore::record_pending(gate, pending_req(tenant, session, call_id))
        .await
        .ok()
        .unwrap_or_else(|| panic!("窄 pending 登记失败"));
    // 原生收件箱提交（hold_or_take_decision ②b 同款 ApprovalCall 形态）
    let inbox_call = adk_core::ApprovalCall {
        scope: scope.clone(),
        request: call,
        reason: "Tool 'bash' requires user approval".into(),
        agent_name: "root".into(),
        invocation_id: "inv-1".into(),
        run_id: None,
        acting: None,
    };
    ApprovalStore::submit_inbox(gate, inbox_call)
        .await
        .ok()
        .unwrap_or_else(|| panic!("收件箱提交失败"));
    (scope, fingerprint)
}

/// 差分实验 CROSS 臂回归锁（NEW-1）：deny 落非执行节点（gate B）→ 执行节点
/// （gate A）恢复扫描 `has_decision` 必须命中（修复前恒 false——静默普通续轮的
/// 直接成因）→ 窄消费取走 Deny → 宽视图/收件箱消费侧收口（pending 清、决定
/// 带 message、收件箱无 open 请求、消费幂等）。
#[tokio::test]
async fn cross_node_deny_decision_is_visible_to_executing_node_resume_scan() {
    let (gate_a, gate_b, tenant, session) = setup_cross_node().await;
    let (scope, fingerprint) =
        dock_on_executing_node(&gate_a, tenant, session, "call-cross-1").await;

    // 修复后前置态自证：停靠未决时恢复扫描不误报（决定未写、pending 在）
    let before = AdkStore::has_decision(&gate_a, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("has_decision 查询失败: {e}"));
    assert!(!before, "未决停靠恢复扫描应为 false（等待决定）");

    // 跨节点 deny：gate B（独立 Tables——非执行节点）窄回填成功；
    // B 的宽视图无此停靠条目（内存分裂态），决定侧镜像桥空转——跨节点缺口原形态
    let wrote = ApprovalStore::decide_by_call(
        &gate_b,
        "call-cross-1",
        ApprovalDecision::Deny {
            reason: "用户拒绝了该操作".into(),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("跨节点窄回填失败"));
    assert!(wrote, "非执行节点 deny 回填成功（决策已持久化可审计）");

    // THE fix：执行节点恢复扫描经窄表跨节点事实源命中（修复前恒 false → 恢复轮
    // 不重派 → 静默普通续轮）
    let has = AdkStore::has_decision(&gate_a, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("has_decision 查询失败: {e}"));
    assert!(
        has,
        "跨节点 deny 后执行节点恢复扫描必须命中（NEW-1：resume 不静默续轮）"
    );

    // 恢复轮工具重入消费（ask_user hold_or_take_decision ① 同款）：窄 take 取走
    // Deny——deny 结果由此随工具错误到达模型
    let taken = ApprovalStore::take_decision(&gate_a, "call-cross-1")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(
            taken,
            Some(ApprovalDecision::Deny { ref reason }) if reason == "用户拒绝了该操作"
        ),
        "执行节点消费跨节点 Deny 决定，实际 {taken:?}"
    );

    // 消费侧收口①：宽视图收敛——pending 清空 + 决定带 message 可取
    let leftover = gate_a
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("adk pending 列举失败: {e}"));
    assert!(
        leftover.is_empty(),
        "消费后宽视图停靠条目清空（收件箱/恢复扫描视图收敛），实际残留 {leftover:?}"
    );
    let approval = AdkStore::take_approval(&gate_a, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    match approval {
        Some(a) => {
            assert!(
                matches!(a.decision, adk_core::ToolConfirmationDecision::Deny),
                "宽视图决定为拒绝，实际 {:?}",
                a.decision
            );
            assert!(
                a.message.as_deref() == Some("用户拒绝了该操作"),
                "Deny reason 经 message 承载（模型可见），实际 {:?}",
                a.message
            );
        }
        None => panic!("消费侧镜像决定应命中 take_approval"),
    }

    // 消费侧收口②：原生收件箱 open 请求随窄消费 withdraw 关单——收件箱视图
    // （GET approvals 数据源）无幽灵条目（OBS-6 CROSS 臂残留形态收口）
    let inbox = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox_by_session 失败: {e}"));
    assert!(
        inbox.is_empty(),
        "消费后收件箱无 open 请求（跨节点 deny 残留 pending 收口），实际 {inbox:?}"
    );

    // 消费幂等：二次 take None、迟到回填 false（决定只消费一次）
    let second = ApprovalStore::take_decision(&gate_a, "call-cross-1")
        .await
        .ok()
        .flatten();
    assert!(second.is_none(), "决定取走即消费（二次 None）");
    let replay = ApprovalStore::decide_by_call(
        &gate_b,
        "call-cross-1",
        ApprovalDecision::Deny {
            reason: "迟到拒绝".into(),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("二次回填失败"));
    assert!(!replay, "决定已消费，迟到回填落 false（幂等）");
}

/// 同节点 deny 决定（对照臂，锚 SAME 形态语义不变）：决定侧镜像桥照常收口
/// ——has_decision 命中、take_approval 带 message、收件箱无 open 请求。
#[tokio::test]
async fn same_node_deny_still_converges_via_mirror_bridge() {
    let (gate_a, _gate_b, tenant, session) = setup_cross_node().await;
    let (scope, fingerprint) =
        dock_on_executing_node(&gate_a, tenant, session, "call-same-1").await;
    // 同节点回填（决定侧 = 执行节点）：镜像桥照常工作（原生 submit 已登记宽
    // pending——decide_by_call 镜像命中）
    let wrote = ApprovalStore::decide_by_call(
        &gate_a,
        "call-same-1",
        ApprovalDecision::Deny {
            reason: "本机拒绝".into(),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("同节点窄回填失败"));
    assert!(wrote, "同节点 deny 回填成功");
    let has = AdkStore::has_decision(&gate_a, &scope, &fingerprint)
        .await
        .unwrap_or_else(|e| panic!("has_decision 查询失败: {e}"));
    assert!(has, "同节点 deny 恢复扫描命中（镜像桥既有语义不变）");
    let approval = AdkStore::take_approval(&gate_a, &scope, &fingerprint)
        .await
        .ok()
        .flatten();
    assert!(
        matches!(&approval, Some(a) if a.message.as_deref() == Some("本机拒绝")),
        "镜像桥决定带 message（既有语义），实际 {approval:?}"
    );
    // 窄消费走收口路径（宽视图已清——mirror 二次反查未命中为无害 no-op）
    let taken = ApprovalStore::take_decision(&gate_a, "call-same-1")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(taken, Some(ApprovalDecision::Deny { ref reason }) if reason == "本机拒绝"),
        "同节点窄消费原样取走，实际 {taken:?}"
    );
    let inbox = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox_by_session 失败: {e}"));
    assert!(
        inbox.is_empty(),
        "同节点形态收件箱同样收口（消费侧 withdraw 兜底决定节点未 resolve 的形态），实际 {inbox:?}"
    );
}
