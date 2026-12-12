//! 等待表落库持久化测试（等待表持久化批）：模拟重启 = 用同一库重建 ApprovalGateImpl
//! 实例（生产语义 = server 进程重启后 ApprovalGateImpl::new(db, tenant) 指向同一
//! SQLite/库），验证挂起审批的回填与消费对重启前登记仍生效。
//!
//! 语义锁定面：
//! 1. 重启恢复主链：登记 → 重建 → REST decide/decide_by_call 回填命中 → 工具重入
//!    take_decision 取走；
//! 2. ask-answer 重启回填：通道失联（submit_ask_answer false）→ decide_by_call 把
//!    文本经 Approve{answer} 落库 → take_decision 取到文本；
//! 3. 既有语义跨重启保持：取走幂等（二次 None）/decide 幂等回执（二次 false）/
//!    C2③ 已决保留 / 无 TTL（等待无超时，过期样本存活到用户决定）/ 超容拒绝 /
//!    cancel 幂等 / ownership 归属；
//! 4. inbox_by_session 重启后窄兜底并入（前端审批卡不丢；只列未决行——已决行
//!    不得复活为可点按钮）。
//!
//! 夹具沿 approval_test.rs 惯例：临时文件 SQLite DSN（db-core 读写双池）+ 全表
//! 迁移；断言全 panic! 形态（clippy unwrap_used deny）。
use approval::ApprovalGateImpl;
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use uuid::Uuid;

/// 夹具：临时文件 SQLite + 全表迁移 + 主实例；db 可克隆供"重启"重建实例。
struct Fixture {
    db: db_core::Database,
    gate: ApprovalGateImpl,
    tenant: Uuid,
    session: Uuid,
}

async fn setup() -> Fixture {
    let file = std::env::temp_dir().join(format!("adk-persist-{}.db", Uuid::now_v7().simple()));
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
    let gate = ApprovalGateImpl::new(db.clone(), tenant);
    Fixture {
        db,
        gate,
        tenant,
        session: Uuid::now_v7(),
    }
}

/// 模拟重启：同库同租户重建 GateImpl（内存宽视图与 ask 通道清零，等待表在库里）。
fn restart(fx: &Fixture) -> ApprovalGateImpl {
    ApprovalGateImpl::new(fx.db.clone(), fx.tenant)
}

/// 窄等待项样本（契约 C 的 ApprovalRequest）。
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

/// 重启恢复主链：登记 → 重建实例 → call_id 寻址回填命中 → take_decision 取走。
#[tokio::test]
async fn restart_restore_decide_by_call_then_tool_take() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-restart-1");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // —— 进程重启：内存表清零，等待表在库里 ——
    let gate2 = restart(&fx);
    // 重启后实例直取：等待项可见（list/ownership/计数全部命中库）
    let listed = gate2
        .list_pending(fx.tenant, Some(fx.session))
        .await
        .ok()
        .unwrap_or_else(|| panic!("重启后列举失败"));
    assert_eq!(listed.len(), 1, "重启后挂起项仍可见");
    let own = gate2
        .ownership(req.request_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("重启后归属不可丢"));
    assert_eq!(own.1, req.owner_user_id, "归属事实源（端点过滤）跨重启保持");
    // REST 回填（call_id 寻址主路径）：命中库行
    let hit = ApprovalStore::decide_by_call(
        &gate2,
        "call-restart-1",
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("重启后回填失败"));
    assert!(hit, "重启后 REST decide_by_call 对重启前登记仍生效");
    // 工具重入（恢复轮重派）：take_decision 从库取走
    let taken = ApprovalStore::take_decision(&gate2, "call-restart-1")
        .await
        .ok()
        .flatten();
    assert_eq!(
        taken,
        Some(ApprovalDecision::Approve { answer: None }),
        "工具重入经库路径取到重启前登记项的决定"
    );
}

/// 重启恢复（request_id 寻址回落路径）：decide 对重启前登记仍生效 + 取走幂等
/// （二次 None）+ 回填幂等（已决二次 false——4101 同形）。
#[tokio::test]
async fn restart_restore_decide_by_request_id_idempotent() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-restart-2");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = restart(&fx);
    let hit = ApprovalStore::decide(
        &gate2,
        req.request_id,
        ApprovalDecision::Deny {
            reason: "重启后拒绝".into(),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("重启后回填失败"));
    assert!(hit, "重启后 REST decide（request_id 寻址）仍生效");
    // 二次回填幂等 false（已决，不覆盖）
    let second = ApprovalStore::decide(
        &gate2,
        req.request_id,
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or(true);
    assert!(!second, "已决项二次回填幂等 false");
    // 工具重入取走 + 二次取走 None（取走幂等）
    let taken = ApprovalStore::take_decision(&gate2, "call-restart-2")
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("决定必须可取"));
    assert!(
        matches!(taken, ApprovalDecision::Deny { ref reason } if reason == "重启后拒绝"),
        "Deny 决定原样取走，实际 {taken:?}"
    );
    let second_take = ApprovalStore::take_decision(&gate2, "call-restart-2")
        .await
        .ok()
        .flatten();
    assert!(second_take.is_none(), "取走幂等：二次 None");
}

/// ask-answer 重启回填：重启后通道失联（submit_ask_answer false）→ 文本经
/// decide_by_call(Approve{answer}) 落库 → take_decision 取到文本（ask_user 工具
/// 重入消费路径）。
#[tokio::test]
async fn restart_restore_ask_answer_text_via_decision_channel() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-restart-3");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = restart(&fx);
    // 运行中文本通道已失联（通道不可持久化）：幂等 false → 端点落停靠回填路径
    let tx_alive = fx
        .gate
        .submit_ask_answer(req.request_id, "迟到文本".into())
        .await
        .ok()
        .unwrap_or(true);
    // 注意：本用例未挂 wait_answer，通道本就缺失——true/false 都合法；
    // 关键断言在重启实例上（通道表清零）
    let _ = tx_alive;
    let delivered = gate2
        .submit_ask_answer(req.request_id, "迟到文本".into())
        .await
        .ok()
        .unwrap_or(true);
    assert!(!delivered, "重启后通道失联：submit_ask_answer 必 false");
    // 端点停靠回填路径：文本收敛为窄决定 Approve{answer} 落库
    let hit = ApprovalStore::decide_by_call(
        &gate2,
        "call-restart-3",
        ApprovalDecision::Approve {
            answer: Some("周三下午".into()),
        },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("停靠回填失败"));
    assert!(hit, "重启后 ask-answer 停靠回填命中");
    // ask_user 工具重入：取到答案文本
    let taken = ApprovalStore::take_decision(&gate2, "call-restart-3")
        .await
        .ok()
        .flatten();
    assert_eq!(
        taken,
        Some(ApprovalDecision::Approve {
            answer: Some("周三下午".into())
        }),
        "ask 答案文本经决定通道跨重启送达工具重入"
    );
}

/// C2③ 跨重启：已决保留语义——重启前已回填未消费，重启后同 call_id 重登记放弃，
/// 早到回填的决定存活可取。
#[tokio::test]
async fn decided_entry_survives_restart_and_re_register() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-c2-restart");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    // 重启前早到回填（REST approve 同款），未消费
    let hit = ApprovalStore::decide_by_call(
        &fx.gate,
        "call-c2-restart",
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or_else(|| panic!("早到回填失败"));
    assert!(hit, "早到回填成功");
    // —— 重启 ——
    let gate2 = restart(&fx);
    // resume 重入：同 call_id 新 request_id 重登记
    gate2
        .record_pending(pending_req(fx.tenant, fx.session, "call-c2-restart"))
        .await
        .ok()
        .unwrap_or_else(|| panic!("重登记失败"));
    // 已决保留：早到回填的决定存活（C2③ 跨重启）
    let taken = ApprovalStore::take_decision(&gate2, "call-c2-restart")
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("早到回填的决定必须跨重启存活"));
    assert_eq!(taken, ApprovalDecision::Approve { answer: None });
    // 重登记被已决保留分支放弃（不产生第二条）；take 消费后行随之出表
    let count = gate2.pending_count(fx.tenant).await.ok().unwrap_or(1);
    assert_eq!(count, 0, "取走即消费删行——已决保留分支未产生第二条");
}

/// 无 TTL 跨重启（审批不超时——docs/approval-timeout-semantics.md）：超"旧 TTL
/// 窗"的样本重启后仍存活、仍可回填消费——真机缺陷回归：15 分钟后点允许全部
/// 4101（旧实现 TTL 已自动拒绝清行）。
#[tokio::test]
async fn no_ttl_stale_pending_survives_restart() {
    let fx = setup().await;
    let mut stale = pending_req(fx.tenant, fx.session, "call-stale-restart");
    stale.created_at = chrono::Utc::now() - chrono::Duration::minutes(16);
    fx.gate
        .record_pending(stale.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("过期样本登记失败"));
    let gate2 = restart(&fx);
    // 重启后再登记一条新鲜项：写入期不再顺手回收旧样本
    let fresh = pending_req(fx.tenant, fx.session, "call-fresh-restart");
    gate2
        .record_pending(fresh.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("新鲜项登记失败"));
    // 旧样本跨重启存活：迟到 decide 仍成功（审批等待无超时）
    let late = ApprovalStore::decide(
        &gate2,
        stale.request_id,
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or(false);
    assert!(late, "超时长样本跨重启仍可回填——不因时长 4101");
    // 消费即删行
    let taken = ApprovalStore::take_decision(&gate2, "call-stale-restart")
        .await
        .ok()
        .flatten();
    assert!(
        matches!(taken, Some(ApprovalDecision::Approve { answer: None })),
        "迟到决定被 take 消费"
    );
    // 新鲜项不受波及
    let count = gate2.pending_count(fx.tenant).await.ok().unwrap_or(1);
    assert_eq!(count, 1, "旧样本消费后仅剩新鲜项");
    let hit = ApprovalStore::decide(
        &gate2,
        fresh.request_id,
        ApprovalDecision::Approve { answer: None },
    )
    .await
    .ok()
    .unwrap_or(false);
    assert!(hit, "新鲜项正常回填");
}

/// 超容拒绝跨重启：重启前登记 512 条，重启后第 513 条仍被拒（COUNT 跨重启生效）。
#[tokio::test]
async fn waiting_cap_enforced_across_restart() {
    let fx = setup().await;
    for i in 0..512 {
        let req = pending_req(fx.tenant, fx.session, &format!("call-cap-r-{i}"));
        fx.gate
            .record_pending(req)
            .await
            .ok()
            .unwrap_or_else(|| panic!("第 {} 条登记必须成功", i + 1));
    }
    let gate2 = restart(&fx);
    let outcome = gate2
        .record_pending(pending_req(fx.tenant, fx.session, "call-cap-r-over"))
        .await;
    assert!(outcome.is_err(), "重启后超容登记必须被拒绝（cap 跨重启）");
    let count = gate2.pending_count(fx.tenant).await.ok().unwrap_or(0);
    assert_eq!(count, 512, "表内条目数封顶 512");
}

/// cancel / ownership / pending_by_address 跨重启：run 收尾清场与端点过滤对重启前
/// 登记项生效；重复清理幂等 false。
#[tokio::test]
async fn cancel_and_ownership_work_across_restart() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-cancel-restart");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = restart(&fx);
    // remember 落规则的命令事实源（pending_by_address）跨重启可读
    let fetched = gate2
        .pending_by_address("call-cancel-restart")
        .await
        .ok()
        .flatten();
    assert_eq!(
        fetched.map(|r| r.preview),
        Some("cargo build".into()),
        "重启后等待项 preview 可读（remember 事实源）"
    );
    // cancel 生效 + 幂等
    let cancelled = gate2
        .cancel_pending("call-cancel-restart")
        .await
        .ok()
        .unwrap_or(false);
    assert!(cancelled, "重启后 cancel 命中");
    let again = gate2
        .cancel_pending("call-cancel-restart")
        .await
        .ok()
        .unwrap_or(true);
    assert!(!again, "重复清理幂等 false");
    // 清场后归属查询 None（端点 4101 同形）
    let own = gate2.ownership(req.request_id).await.ok().flatten();
    assert!(own.is_none(), "清理后归属不可得（4101 不泄露）");
}

/// inbox_by_session 重启后窄兜底并入：宽面（内存）重启丢失，窄面（库）条目并入
/// ——前端审批卡不丢（requestId 为窄 UUID 形态，双寻址命中）。
#[tokio::test]
async fn inbox_by_session_falls_back_to_persisted_rows() {
    let fx = setup().await;
    fx.gate
        .record_pending(pending_req(fx.tenant, fx.session, "call-inbox-restart"))
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = restart(&fx);
    let items = gate2
        .inbox_by_session(fx.session)
        .await
        .ok()
        .unwrap_or_else(|| panic!("收件箱视图失败"));
    assert_eq!(items.len(), 1, "重启后审批卡经窄兜底保留");
    assert_eq!(items[0].call_id, "call-inbox-restart");
    assert_eq!(items[0].tool, "bash");
    // 他会话不可见（会话过滤）
    let other = gate2
        .inbox_by_session(Uuid::now_v7())
        .await
        .ok()
        .unwrap_or_else(|| panic!("收件箱视图失败"));
    assert!(other.is_empty(), "他会话不可见");
}

/// 运行中通道活跃闭环回归（answer_tx 内存语义不动）：wait_answer 挂通道 →
/// submit_ask_answer 送达；cancel 关闭通道（waiter 收 Err）。
#[tokio::test]
async fn live_answer_channel_semantics_unchanged() {
    let fx = setup().await;
    let req = pending_req(fx.tenant, fx.session, "call-live-channel");
    fx.gate
        .record_pending(req.clone())
        .await
        .ok()
        .unwrap_or_else(|| panic!("登记失败"));
    let gate2 = fx.gate.clone();
    let id = req.request_id;
    let waiter = tokio::spawn(async move { gate2.wait_answer(id).await });
    // 轮询等待通道挂上（wait_answer 挂通道前置一次行存在性库查询，固定 sleep 在
    // 机器负载下不够——submit 幂等 false 不消费，通道挂上后必 true）
    let mut delivered = false;
    for _ in 0..200 {
        if fx
            .gate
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
    assert!(delivered, "活跃通道文本回填成功");
    let answer = waiter.await.ok().and_then(|r| r.ok()).unwrap_or_default();
    assert_eq!(answer, "确认继续", "询问型工具取到文本答案");
}

/// 评审 I1：replaced-DELETE 的已决保护——同 call_id 已决行在重登记的 replaced
/// 清理中不被物理删除（C2③ 并发形态：SELECT replaced 与 DELETE 之间的窗口内
/// 并发 decide 置已决，条件 DELETE 拒删；修复前已决行被物理删除即丢决定）。
#[tokio::test]
async fn replaced_delete_spares_decided_row() {
    let fx = setup().await;
    let call = "call-i1-replaced";
    // 首登记（request A）
    fx.gate
        .record_pending(pending_req(fx.tenant, fx.session, call))
        .await
        .ok()
        .unwrap_or_else(|| panic!("首登记失败"));
    // 并发 decide 置已决（窗口内交错——I1 场景）
    let hit =
        ApprovalStore::decide_by_call(&fx.gate, call, ApprovalDecision::Approve { answer: None })
            .await
            .ok()
            .unwrap_or_else(|| panic!("回填失败"));
    assert!(hit, "回填命中");
    // 重登记（request B 同 call_id）——触发 replaced 清理路径
    fx.gate
        .record_pending(pending_req(fx.tenant, fx.session, call))
        .await
        .ok()
        .unwrap_or_else(|| panic!("重登记失败"));
    // 已决行存活：早到决定仍可取走（未被 replaced-DELETE 物理删除）
    let taken = ApprovalStore::take_decision(&fx.gate, call)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("已决行必须存活（I1 修复：条件 DELETE 拒删已决行）"));
    assert_eq!(taken, ApprovalDecision::Approve { answer: None });
    // 重登记 request B 经 C2③ 放弃（不产生第二条）；take 消费后行随之出表
    let count = fx.gate.pending_count(fx.tenant).await.ok().unwrap_or(1);
    assert_eq!(count, 0, "取走即消费删行——已决保留分支未产生第二条");
}
