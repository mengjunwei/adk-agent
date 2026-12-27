//! goal 校验轮测试（F1 功能增强批）：独立文件面——与既有 lifecycle_test 错峰
//! （并行批测试卫生面不同文件零冲突）。
//!
//! 覆盖：goal_verdict 解析鲁棒性（大小写/markdown 包裹/判定词变体/None 面）、
//! should_verify 触发判定（禁用/每 N 轮/预算水位/无预算）、verification_prompt
//! 形态、编排面 on_finished 校验轮分派（verdict=complete 置 complete 停链 /
//! incomplete 续跑常规轮 / 解析失败保守续跑）与续跑触发（第 N 轮插校验轮——
//! input 携带 verify 标记 + 校验 prompt）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok，禁 unwrap/expect
//! （goal 测试面同款）。
use std::sync::{Arc, Mutex};

use adk_core::{DurableRunStore, RunFilter, RunState};
use adk_session::SqliteRunStore;
use goal::lifecycle::{
    GOAL_VERDICT_PREFIX, GoalLifecycle, continuation_prompt, goal_verdict, should_verify,
    verification_prompt,
};
use goal::store::{GoalEventSink, GoalStore};
use goal::worker::{GoalWorkerConfig, RunContext, RunEnd, RunOutcomeSink};
use serde_json::{Value, json};
use util::AppResult;
use uuid::Uuid;
use wire::dto::GoalSnapshot;

/// 测试租户/属主（store_test 同款常量口径）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const USER: &str = "22222222-2222-2222-2222-222222222222";
/// 默认团队（会话归属域；session-store fallback_team 命中行）。
const PROJECT: &str = "78000000-0000-7000-8000-000000000001";
const TEAM: &str = "66666666-6666-6666-6666-666666666666";
const QUEUE: &str = "goal-verify-q";
const TS: &str = "2026-12-09T00:00:00Z";

fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 记录 GoalUpdated 推送序列（complete 断言面）。
struct GoalRecorder(Mutex<Vec<GoalSnapshot>>);

impl GoalRecorder {
    fn snapshot(&self) -> Vec<GoalSnapshot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl GoalEventSink for GoalRecorder {
    fn on_goal_updated(&self, goal: &GoalSnapshot) -> AppResult<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(goal.clone());
        Ok(())
    }
}

/// 编排面夹具：GoalLifecycle 直构（真实 GoalStore + SqliteRunStore +
/// DbSessionService；run 链用 on_finished 直调模拟——worker pump 不在本测试面）。
/// `verify_every_rounds` 由测试指定（0 = 禁用对照）。
struct Rig {
    runs: Arc<SqliteRunStore>,
    goals: Arc<GoalStore>,
    lifecycle: Arc<GoalLifecycle>,
    updates: Arc<GoalRecorder>,
    tenant: Uuid,
}

impl Rig {
    async fn new(verify_every_rounds: u32) -> Self {
        let db = match db_core::Database::test_sqlite().await {
            Ok(db) => db,
            Err(e) => panic!("夹具失败：{e:?}"),
        };
        if let Err(e) = db_migration::migrate(&db).await {
            panic!("业务库迁移失败：{e:?}");
        }
        // FK 父行链 tenants → users → sessions（store_test 同款）
        let tenant = uid(TENANT);
        let user = uid(USER);
        use sea_orm::ConnectionTrait;
        for (sql, values) in [
            (
                "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("goal-verify-test".into())),
                    sea_orm::Value::String(Some(TS.into())),
                ],
            ),
            (
                "INSERT INTO users (id, username, password_hash, display_name, created_at) \
                 VALUES (?, ?, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(user)),
                    sea_orm::Value::String(Some("goal-verify-tester".into())),
                    sea_orm::Value::String(Some("hash".into())),
                    sea_orm::Value::String(Some("校验轮测试用户".into())),
                    sea_orm::Value::String(Some(TS.into())),
                ],
            ),
            // 会话自组织基座迁移起归属团队：fallback_team 需要租户已有未归档 teams 行
            (
                "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
                 VALUES (?, ?, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(uid(TEAM))),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::String(Some("默认团队".into())),
                    sea_orm::Value::Uuid(Some(user)),
                    sea_orm::Value::String(Some(TS.into())),
                ],
            ),
            // 供应商行（sessions.provider_id 必选语义 FK 父行）
            (
                "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
                 api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
                 VALUES (?, ?, ?, 'goal-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
                vec![
                    sea_orm::Value::Uuid(Some(uid("goal-provider"))),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(uid(TEAM))),
                    sea_orm::Value::Uuid(Some(user)),
                ],
            ),
            // 默认项目行（sessions.project_id 必选语义挂点兜底）
            (
                "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
                 created_at, updated_at) \
                 VALUES (?, ?, ?, '默认项目', NULL, ?, ?, ?)",
                vec![
                    sea_orm::Value::Uuid(Some(uid(PROJECT))),
                    sea_orm::Value::Uuid(Some(tenant)),
                    sea_orm::Value::Uuid(Some(uid(TEAM))),
                    sea_orm::Value::Uuid(Some(user)),
                    sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
                    sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
                ],
            ),
        ] {
            db.conn()
                .execute_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    sql,
                    values,
                ))
                .await
                .unwrap_or_else(|e| panic!("租户/属主父行造数失败：{e}"));
        }
        let storage_cfg = config::StorageSection {
            backend: "local".into(),
            endpoint: std::env::temp_dir()
                .join(format!("goal-verify-{}", Uuid::now_v7().simple()))
                .display()
                .to_string(),
            bucket: String::new(),
            ..Default::default()
        };
        let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
            Ok(s) => s,
            Err(e) => panic!("对象存储构造失败：{e}"),
        };
        let sessions = Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), objects),
        ));
        let file =
            std::env::temp_dir().join(format!("goal-verify-runs-{}.db", Uuid::now_v7().simple()));
        let url = format!(
            "sqlite://{}?mode=rwc",
            file.to_string_lossy().replace('\\', "/")
        );
        let runs = match SqliteRunStore::new(&url).await {
            Ok(s) => s,
            Err(e) => panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message),
        };
        if let Err(e) = runs.migrate().await {
            panic!("adk_runs 迁移失败：{} {}", e.code, e.message);
        }
        let runs = Arc::new(runs);
        let goals = Arc::new(GoalStore::new(db));
        let updates = Arc::new(GoalRecorder(Mutex::new(Vec::new())));
        let cfg = GoalWorkerConfig {
            queue: QUEUE.into(),
            worker_id: "verify-worker".into(),
            lease_ttl: std::time::Duration::from_secs(5),
            poll_interval: std::time::Duration::from_millis(20),
            heartbeat_interval: std::time::Duration::from_millis(200),
            max_attempts: 3,
            empty_run_blocked_threshold: 3,
            run_budget: config::GoalRunBudget::default(),
            target: "goal_verify_agent".into(),
            wait_until_secs: None,
            activity_hook: None,
            event_forwarder: None,
            approval_service: None,
            audit: None,
            verify_every_rounds,
        };
        let lifecycle = Arc::new(GoalLifecycle::new(
            goals.clone(),
            runs.clone() as Arc<dyn DurableRunStore>,
            sessions,
            updates.clone() as Arc<dyn GoalEventSink>,
            cfg,
        ));
        Self {
            runs,
            goals,
            lifecycle,
            updates,
            tenant,
        }
    }

    /// start_goal 便捷封装（session UUID 由测试生成——sessions 行由 ensure_session 建）。
    async fn start_goal(&self, objective: &str, token_budget: Option<i64>) -> GoalSnapshot {
        let session = Uuid::now_v7();
        match self
            .lifecycle
            .start_goal(self.tenant, USER, session, objective, token_budget)
            .await
        {
            Ok(snap) => snap,
            Err(e) => panic!("start_goal 失败：{e}"),
        }
    }

    /// 模拟一轮正常完成（on_finished 直调——独立 run_id 防重放拦截）。
    /// `usage` 为本轮累计（记账 delta = usage − 轮簿基线；水位测试用）。
    async fn finish_round(&self, goal: &GoalSnapshot, text: &str, verify: bool) {
        self.finish_round_usage(goal, text, verify, 100).await;
    }

    /// 指定 usage 的完成轮（预算水位测试用）。
    async fn finish_round_usage(&self, goal: &GoalSnapshot, text: &str, verify: bool, usage: i64) {
        let ctx = RunContext {
            run_id: format!("round-{}", Uuid::now_v7().simple()),
            goal_id: Some(goal.goal_id.clone()),
            tenant_id: Some(self.tenant.to_string()),
            user_id: USER.into(),
            session_id: Some(goal.session_id.clone()),
            source: None,
        };
        // on_started 重置轮簿（真实 pump 同序——重放拦截面需要）
        self.lifecycle
            .on_started(&ctx)
            .await
            .unwrap_or_else(|e| panic!("on_started 失败：{e}"));
        let result = json!({ "text": text, "verify": verify });
        self.lifecycle
            .on_finished(&ctx, &RunEnd::Completed(result), usage)
            .await
            .unwrap_or_else(|e| panic!("on_finished 失败：{e}"));
    }

    /// 队列内待认领 run 的 input 列表（时间序）。
    async fn queued_inputs(&self) -> Vec<Value> {
        match self.runs.list(RunFilter::default().queue(QUEUE)).await {
            Ok(list) => list
                .into_iter()
                .filter(|r| r.state == RunState::Queued)
                .map(|r| r.input)
                .collect(),
            Err(e) => panic!("runs.list 失败：{} {}", e.code, e.message),
        }
    }

    /// goal 当前快照。
    async fn goal(&self, goal_id: &str) -> GoalSnapshot {
        match self.goals.get(uid(goal_id)).await {
            Ok(Some(snap)) => snap,
            Ok(None) => panic!("goal {goal_id} 行应存在"),
            Err(e) => panic!("goals.get 失败：{e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// goal_verdict 解析鲁棒性（纯函数表测）
// ---------------------------------------------------------------------------

#[test]
fn goal_verdict_parses_complete_and_incomplete() {
    assert_eq!(
        goal_verdict("GOAL_VERDICT: complete 目标已达成"),
        Some(true)
    );
    assert_eq!(
        goal_verdict("GOAL_VERDICT: incomplete 还差一步"),
        Some(false)
    );
    // 大小写不敏感
    assert_eq!(goal_verdict("goal_verdict: Complete"), Some(true));
    assert_eq!(goal_verdict("GOAL_VERDICT: INCOMPLETE"), Some(false));
    // 判定词变体
    assert_eq!(goal_verdict("GOAL_VERDICT: completed"), Some(true));
    assert_eq!(goal_verdict("GOAL_VERDICT: not_complete"), Some(false));
    // 冒号后带空白/多段落首词命中
    assert_eq!(
        goal_verdict("GOAL_VERDICT:   complete\n理由：全部完成"),
        Some(true)
    );
}

#[test]
fn goal_verdict_strips_markdown_wrapping() {
    // 代码栅栏包裹
    assert_eq!(goal_verdict("```\nGOAL_VERDICT: complete\n```"), Some(true));
    // 粗体包裹
    assert_eq!(goal_verdict("**GOAL_VERDICT: incomplete**"), Some(false));
}

#[test]
fn goal_verdict_none_on_absent_or_unrecognizable() {
    // 前缀缺席（普通轮文本）
    assert_eq!(goal_verdict("目标基本完成了"), None);
    assert_eq!(goal_verdict("GOAL_COMPLETE: 完成了"), None);
    // 前缀在场但判定词不可识别（保守 None——调用方按未完成续跑）
    assert_eq!(goal_verdict("GOAL_VERDICT: unknown"), None);
    assert_eq!(goal_verdict("GOAL_VERDICT:"), None);
    // 空文本
    assert_eq!(goal_verdict(""), None);
    // 中文判定词不识别（协议面收敛单出口）
    assert_eq!(goal_verdict("GOAL_VERDICT: 是的完成了"), None);
}

#[test]
fn goal_verdict_prefix_constant_shape() {
    assert_eq!(GOAL_VERDICT_PREFIX, "GOAL_VERDICT:");
    // 协议前缀与显式完成协议不同名（两通道不串扰）
    assert_ne!(GOAL_VERDICT_PREFIX, goal::lifecycle::GOAL_COMPLETE_PREFIX);
}

// ---------------------------------------------------------------------------
// should_verify 触发判定（纯函数表测）
// ---------------------------------------------------------------------------

#[test]
fn should_verify_disabled_at_zero() {
    let goal = snap(3, None, 0);
    assert!(!should_verify(&goal, 0), "0 = 禁用校验轮");
}

#[test]
fn should_verify_round_based_trigger() {
    // run_seq=4 → 下一轮 5，N=5 命中
    let goal = snap(4, None, 0);
    assert!(should_verify(&goal, 5));
    // run_seq=3 → 下一轮 4，未命中
    let goal = snap(3, None, 0);
    assert!(!should_verify(&goal, 5));
    // run_seq=9 → 下一轮 10，N=5 命中（每 N 轮循环）
    let goal = snap(9, None, 0);
    assert!(should_verify(&goal, 5));
}

#[test]
fn should_verify_budget_watermark_trigger() {
    // 无预算：只按轮次判定
    let goal = snap(1, None, 0);
    assert!(!should_verify(&goal, 5));
    // 有预算且剩余充足（used 100/1000 → 剩余 90%）：轮次未命中不触发
    let goal = snap(1, Some(1000), 100);
    assert!(!should_verify(&goal, 5));
    // 预算水位（used 800/1000 → 剩余 20% ≤ 25%）：无论轮次触发
    let goal = snap(1, Some(1000), 800);
    assert!(should_verify(&goal, 5));
    // 预算已尽/超用（remaining 钳 0）：恒触发（收口校验）
    let goal = snap(1, Some(1000), 1000);
    assert!(should_verify(&goal, 5));
    let goal = snap(1, Some(1000), 1200);
    assert!(should_verify(&goal, 5));
    // 非正预算（防御面）：不触发预算水位
    let goal = snap(1, Some(0), 0);
    assert!(!should_verify(&goal, 5));
}

/// 快照便捷构造（run_seq/token_budget/tokens_used 三参数——其余字段零值）。
fn snap(run_seq: i64, token_budget: Option<i64>, tokens_used: i64) -> GoalSnapshot {
    GoalSnapshot {
        goal_id: Uuid::now_v7().to_string(),
        session_id: Uuid::now_v7().to_string(),
        objective: "测试目标".into(),
        status: "active".into(),
        pause_reason: None,
        token_budget,
        tokens_used,
        run_seq,
        consecutive_empty_runs: 0,
        time_used_seconds: 0,
        created_at: TS.into(),
        updated_at: TS.into(),
    }
}

// ---------------------------------------------------------------------------
// verification_prompt 形态
// ---------------------------------------------------------------------------

#[test]
fn verification_prompt_carries_objective_and_verdict_instruction() {
    let goal = snap(2, Some(5000), 400);
    let prompt = verification_prompt(&goal, Some("上一轮结果摘要"));
    assert!(
        prompt.contains("verification round"),
        "校验轮身份自明：{prompt}"
    );
    assert!(prompt.contains("测试目标"), "objective 嵌入");
    assert!(prompt.contains("4600"), "剩余预算嵌入（5000-400）");
    assert!(prompt.contains("上一轮结果摘要"), "上一轮结果嵌入");
    assert!(prompt.contains(GOAL_VERDICT_PREFIX), "结构化判定指令在场");
    assert!(
        prompt.contains("GOAL_VERDICT: incomplete"),
        "双分支指令完整"
    );
    // 无上一轮结果：摘要段省略（continuation_prompt 同构口径）
    let prompt = verification_prompt(&goal, None);
    assert!(!prompt.contains("Previous round result"));
    // 与续跑 prompt 可区分（校验轮不携带续跑指令）
    let continuation = continuation_prompt(&goal, None);
    assert!(continuation.contains("GOAL_COMPLETE"));
    assert!(
        !prompt.contains("GOAL_COMPLETE:"),
        "校验轮 prompt 不含显式宣告协议"
    );
}

// ---------------------------------------------------------------------------
// 完成核销铁则形态（2026-12-20，CC 2.1.350 模式）
// ---------------------------------------------------------------------------

#[test]
fn verification_prompt_carries_completion_iron_rules() {
    let goal = snap(2, Some(5000), 400);
    let prompt = verification_prompt(&goal, None);
    // 人的步骤人做了才算完成：停下等待不算
    assert!(
        prompt.contains("belongs to a human"),
        "人的步骤铁则在场：{prompt}"
    );
    assert!(
        prompt.contains("asking and waiting is not done"),
        "停下等待不算完成锚点"
    );
    // 对外发送以实际送达为准：草稿不算
    assert!(
        prompt.contains("actually delivered"),
        "实际送达锚点：{prompt}"
    );
    assert!(prompt.contains("a draft does not"), "草稿不算锚点");
    // 铁则段不携带续跑指令与显式宣告协议（口径同 verification_prompt 形态测试）
    assert!(!prompt.contains("Continue executing"));
    assert!(!prompt.contains("GOAL_COMPLETE:"));
}

// ---------------------------------------------------------------------------
// 编排面：on_finished 校验轮分派与续跑触发
// ---------------------------------------------------------------------------

/// 第 N 轮续跑插校验轮：N=2（小 N 便于模拟）——首轮完成后续跑轮 2（verify=true、
/// 校验 prompt），校验轮 verdict=incomplete → 再续跑轮 3（verify=false、常规
/// prompt）。队列断言含 start_goal 首轮（基线 1）。
#[tokio::test]
async fn continuation_inserts_verification_round_at_nth_round() {
    let rig = Rig::new(2).await;
    let goal = rig.start_goal("每两轮校验一次的目标", None).await;
    // 首轮（seq=1）正常完成 → 续跑轮 seq=2：N=2 命中 → 校验轮
    rig.finish_round(&goal, "推进了一些", false).await;
    let inputs = rig.queued_inputs().await;
    assert_eq!(inputs.len(), 2, "start_goal 首轮 + 一续跑轮");
    let latest = &inputs[inputs.len() - 1];
    assert_eq!(
        latest.get("verify").and_then(Value::as_bool),
        Some(true),
        "第 N 轮续跑携带校验标记"
    );
    let prompt = latest
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        prompt.contains("verification round"),
        "校验轮 prompt 换装：{prompt}"
    );
    // 校验轮（seq=2）verdict=incomplete → 常规续跑轮 seq=3（verify=false）
    rig.finish_round(&goal, "GOAL_VERDICT: incomplete 尚未达成", true)
        .await;
    let inputs = rig.queued_inputs().await;
    assert_eq!(inputs.len(), 3, "incomplete 判定续跑常规轮");
    let latest = &inputs[inputs.len() - 1];
    assert_eq!(
        latest.get("verify").and_then(Value::as_bool),
        Some(false),
        "校验轮 incomplete 后续跑常规轮"
    );
    let prompt = latest
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        prompt.contains("GOAL_COMPLETE"),
        "常规轮走 continuation prompt：{prompt}"
    );
}

/// 校验轮 verdict=complete → 置 complete 停链（不再 enqueue + complete 快照推送）。
#[tokio::test]
async fn verification_verdict_completes_and_stops_chain() {
    let rig = Rig::new(2).await;
    let goal = rig.start_goal("校验判定完成停链目标", None).await;
    rig.finish_round(&goal, "推进", false).await; // → 校验轮 seq=2
    let before = rig.queued_inputs().await.len();
    // 校验轮 verdict=complete
    rig.finish_round(&goal, "GOAL_VERDICT: complete 目标已全部达成", true)
        .await;
    let after = rig.queued_inputs().await.len();
    assert_eq!(after, before, "complete 判定停链（无续跑轮入队）");
    let snap = rig.goal(&goal.goal_id).await;
    assert_eq!(snap.status, "complete", "校验判定置 complete");
    let updates = rig.updates.snapshot();
    let last = updates.last().unwrap_or_else(|| panic!("应有推送"));
    assert_eq!(last.status, "complete", "complete 快照已推送");
}

/// 校验轮解析失败（无 GOAL_VERDICT 前缀）保守续跑——不停链不误停。
#[tokio::test]
async fn verification_parse_failure_falls_through_to_continuation() {
    let rig = Rig::new(2).await;
    let goal = rig.start_goal("解析失败保守续跑目标", None).await;
    rig.finish_round(&goal, "推进", false).await; // → 校验轮 seq=2
    // 校验轮输出无前缀（模型未遵守协议）
    rig.finish_round(&goal, "看起来差不多了吧", true).await;
    let inputs = rig.queued_inputs().await;
    assert_eq!(
        inputs.len(),
        3,
        "start_goal 首轮 + 校验轮 + 解析失败保守续跑轮"
    );
    let latest = &inputs[inputs.len() - 1];
    assert_eq!(
        latest.get("verify").and_then(Value::as_bool),
        Some(false),
        "续跑常规轮（下一轮可再触发校验）"
    );
    let snap = rig.goal(&goal.goal_id).await;
    assert_eq!(snap.status, "active", "解析失败不停链");
}

/// verify_every_rounds=0（禁用）：全程常规续跑，无校验轮插入。
#[tokio::test]
async fn disabled_verification_never_inserts_rounds() {
    let rig = Rig::new(0).await;
    let goal = rig.start_goal("禁用校验轮目标", None).await;
    for round in 1..=3 {
        rig.finish_round(&goal, &format!("第 {round} 轮推进"), false)
            .await;
    }
    let inputs = rig.queued_inputs().await;
    assert_eq!(inputs.len(), 4, "start_goal 首轮 + 三轮常规续跑");
    assert!(
        inputs
            .iter()
            .all(|i| i.get("verify").and_then(Value::as_bool) == Some(false)),
        "禁用态全程无校验标记"
    );
}

/// 预算水位触发：N 极大（=禁轮次面）但剩余 ≤25% 时插校验轮。
#[tokio::test]
async fn budget_watermark_triggers_verification_round() {
    let rig = Rig::new(1000).await; // 轮次触发面等效禁用（模拟轮次有限）
    let goal = rig.start_goal("预算水位校验目标", Some(1000)).await;
    // 首轮完成（usage=100 → used=100，剩余 90%）：未触发，常规续跑
    rig.finish_round(&goal, "推进", false).await;
    let inputs = rig.queued_inputs().await;
    assert_eq!(
        inputs
            .last()
            .and_then(|i| i.get("verify"))
            .and_then(Value::as_bool),
        Some(false),
        "预算充足时不插校验轮"
    );
    // 该常规轮完成（usage=800，新轮簿 delta=800 → used=900 → 剩余 10% ≤ 25%）
    rig.finish_round_usage(&goal, "再推进", false, 800).await;
    let inputs = rig.queued_inputs().await;
    assert_eq!(
        inputs
            .last()
            .and_then(|i| i.get("verify"))
            .and_then(Value::as_bool),
        Some(true),
        "预算水位（剩余 ≤25%）触发校验轮"
    );
    let prompt = inputs
        .last()
        .and_then(|i| i.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        prompt.contains("verification round"),
        "水位触发轮走校验 prompt：{prompt}"
    );
}
