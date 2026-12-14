//! GoalStore 五态 CASE 状态机测试（SQLite `test_sqlite` + `db_migration::migrate` 装配）。
//! 覆盖五态状态机全部语义：create 覆盖规则 / update 终态冻结与预算回落 /
//! pause 仅 active / 记账原子切换与 CAS / 连击计数 / run_seq 仅 active 递增。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok / is_err，禁 unwrap/expect。
use goal::{AccountingMode, GoalStatus, GoalStore};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, Value};
use util::AppError;
use uuid::Uuid;

/// 测试固定租户（各测试独立 db 文件，同库内唯一）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
/// 测试固定属主。
const USER: &str = "22222222-2222-2222-2222-222222222222";
/// 默认团队（会话归属域；sessions.team_id NOT NULL FK→teams）。
const PROJECT: &str = "70000000-0000-7000-8000-000000000001";
const TEAM: &str = "33333333-3333-3333-3333-333333333333";
const TS: &str = "2026-12-06T00:00:00Z";

/// 字符串转 Uuid（测试常量恒合法；解析失败返回 nil uuid 会让后续断言可见地失败）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 装配迁移完成的库并 seed FK 父行链 tenants → users → sessions
/// （foreign_keys=ON 时 goals 插入依赖父行）；返回 GoalStore 与会话 id。
async fn setup(session: &str) -> (GoalStore, Uuid) {
    let db = match db_core::Database::test_sqlite().await {
        Ok(db) => db,
        Err(e) => panic!("夹具失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("迁移失败：{e:?}");
    }
    let session_id = seed_session(db.conn(), session).await;
    (GoalStore::new(db), session_id)
}

/// seed 一条会话父行（固定租户/属主，同库各测试独立）。uuid 列一律参数化绑定
/// Value::Uuid（sqlx sqlite 下为 BLOB 形态）——与 GoalStore 的绑定形态对称，
/// 保证 foreign_keys=ON 时 goals.session_id 的 FK 校验可命中。
async fn seed_session(conn: &DatabaseConnection, session: &str) -> Uuid {
    let tenant = uid(TENANT);
    let user = uid(USER);
    let session_id = uid(session);
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                Value::Uuid(Some(tenant)),
                Value::String(Some("goal-store-test".into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                Value::Uuid(Some(user)),
                Value::String(Some("goal-store-tester".into())),
                Value::String(Some("hash".into())),
                Value::String(Some("goal store 测试用户".into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            // 会话自组织基座迁移起归属团队：teams.created_by FK→users，置于 users 后
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(tenant)),
                Value::String(Some("默认团队".into())),
                Value::Uuid(Some(user)),
                Value::String(Some(TS.into())),
            ],
        ),
        // 供应商行（sessions.provider_id 必选语义 FK 父行）
        (
            "INSERT INTO llm_providers (id, tenant_id, team_id, name, protocol, base_url, \
             api_key_enc, key_suffix, enabled, owner_user_id, visibility) \
             VALUES (?, ?, ?, 'store-provider', 1, 'https://example.invalid/v1', NULL, NULL, 1, ?, 1)",
            vec![
                Value::Uuid(Some(uid("store-provider"))),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(user)),
            ],
        ),
        (
            // 默认项目行（sessions.project_id 必选语义 FK 父行——NOT EXISTS 幂等）
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, \
             archived_at, created_at, updated_at) \
             VALUES (?, ?, ?, '默认项目', NULL, ?, NULL, ?, ?)",
            vec![
                Value::Uuid(Some(uid(PROJECT))),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(user)),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
            ],
        ),
        (
            "INSERT INTO sessions (id, tenant_id, owner_user_id, team_id, visibility, source, last_active_at, created_at, updated_at, project_id, provider_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, (SELECT p.id FROM projects p WHERE p.team_id = ? AND p.name = '默认项目'), \
             (SELECT lp.id FROM llm_providers lp WHERE lp.team_id = ? AND lp.name = 'store-provider'))",
            vec![
                Value::Uuid(Some(session_id)),
                Value::Uuid(Some(tenant)),
                Value::Uuid(Some(user)),
                Value::Uuid(Some(uid(TEAM))),
                Value::SmallInt(Some(2)), // VISIBILITY_PRIVATE
                Value::SmallInt(Some(1)),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::String(Some(TS.into())),
                Value::Uuid(Some(uid(TEAM))),
                Value::Uuid(Some(uid(TEAM))),
            ],
        ),
    ] {
        if conn
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await
            .is_err()
        {
            panic!("父行造数失败 [{sql}]");
        }
    }
    session_id
}

const SESSION_A: &str = "a0000000-0000-7111-8000-000000000001";
const SESSION_B: &str = "a0000000-0000-7222-8000-000000000002";
const SESSION_C: &str = "a0000000-0000-7333-8000-000000000003";

/// 从快照解析 goal_id（测试入参用）。
fn goal_uid(snap: &wire::dto::GoalSnapshot) -> Uuid {
    uid(&snap.goal_id)
}

// ---------- create ----------

#[tokio::test]
async fn create_then_get_roundtrip() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store
        .create(tenant, session, "  把仓库测试补齐到全绿  ", Some(100000))
        .await
    {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    assert_eq!(
        snap.objective, "把仓库测试补齐到全绿",
        "objective 读回一致（trim 落库）"
    );
    assert_eq!(snap.session_id, session.to_string(), "session_id 一致");
    assert_eq!(snap.status, "active", "新建 goal 缺省 active");
    assert_eq!(snap.token_budget, Some(100000), "token_budget 读回一致");
    assert_eq!(snap.tokens_used, 0, "新建 tokens_used=0");
    assert_eq!(snap.run_seq, 0, "新建 run_seq=0");
    assert_eq!(snap.consecutive_empty_runs, 0, "新建连击计数=0");
    assert_eq!(snap.pause_reason, None, "新建 pause_reason=None");

    // get_for_session 读回一致
    let got = match store.get_for_session(tenant, session).await {
        Ok(Some(got)) => got,
        other => panic!("get_for_session 必须命中：{other:?}"),
    };
    assert_eq!(got.goal_id, snap.goal_id, "单会话单 goal：读回同一行");
    assert_eq!(got.objective, snap.objective);
    assert_eq!(got.status, snap.status);

    // get(goal_id) 读回一致
    let by_id = match store.get(goal_uid(&snap)).await {
        Ok(Some(got)) => got,
        other => panic!("get 必须命中：{other:?}"),
    };
    assert_eq!(by_id.goal_id, snap.goal_id);

    // objective 超 4096 报 Invalid
    let long = "长".repeat(4097);
    match store.create(tenant, session, &long, None).await {
        Err(AppError::Invalid(_)) => {}
        other => panic!("超长 objective 必须报 Invalid：{:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn create_replaces_only_complete_goal() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let first = match store.create(tenant, session, "旧目标", Some(500)).await {
        Ok(snap) => snap,
        Err(e) => panic!("首次 create 失败：{e:?}"),
    };
    let first_id = goal_uid(&first);

    // active goal 不可覆盖 → Conflict
    match store.create(tenant, session, "新目标", None).await {
        Err(AppError::Conflict(_)) => {}
        other => panic!("active goal 不可被新 goal 覆盖：{:?}", other.map(|_| ())),
    }

    // 转入 paused 同样不可覆盖
    match store.pause_if_active(first_id).await {
        Ok(Some(_)) => {}
        other => panic!("pause_if_active 必须命中：{other:?}"),
    }
    match store.create(tenant, session, "新目标", None).await {
        Err(AppError::Conflict(_)) => {}
        other => panic!("paused goal 不可被新 goal 覆盖：{:?}", other.map(|_| ())),
    }

    // complete 是唯一可覆盖终态：整体覆盖且业务字段重置
    match store
        .update(first_id, None, Some(GoalStatus::Complete), None, None)
        .await
    {
        Ok(Some(_)) => {}
        other => panic!("转 complete 失败：{other:?}"),
    }
    let second = match store.create(tenant, session, "新目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("complete goal 必须可被覆盖：{e:?}"),
    };
    assert_ne!(second.goal_id, first.goal_id, "覆盖后生成新 goal_id");
    assert_eq!(second.status, "active", "覆盖后新 goal 为 active");
    assert_eq!(second.objective, "新目标", "objective 已替换");
    assert_eq!(second.token_budget, None, "token_budget 已重置");
    assert_eq!(second.tokens_used, 0, "tokens_used 已重置");
    assert_eq!(second.run_seq, 0, "run_seq 已重置");
    assert_eq!(second.consecutive_empty_runs, 0, "连击计数已重置");
    assert_eq!(second.pause_reason, None, "pause_reason 已重置");
}

// ---------- update（CASE ①）----------

#[tokio::test]
async fn update_complete_is_terminal() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "原目标", Some(1000)).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);
    match store
        .update(goal, None, Some(GoalStatus::Complete), None, None)
        .await
    {
        Ok(Some(_)) => {}
        other => panic!("转 complete 失败：{other:?}"),
    }

    // 终态冻结：objective / status / token_budget 请求全部不生效，返回原快照
    let after = match store
        .update(
            goal,
            Some("篡改文本"),
            Some(GoalStatus::Active),
            Some(999999),
            None,
        )
        .await
    {
        Ok(Some(snap)) => snap,
        Ok(None) => panic!("complete 行存在，update 必须返回原快照"),
        Err(e) => panic!("update 失败：{e:?}"),
    };
    assert_eq!(after.status, "complete", "终态不可改");
    assert_eq!(after.objective, "原目标", "终态下 objective 冻结");
    assert_eq!(after.token_budget, Some(1000), "终态下 token_budget 冻结");
}

#[tokio::test]
async fn update_budget_limited_not_overridden_by_paused() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "预算目标", Some(100)).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);
    // 记账超预算 → budget_limited
    let limited = match store
        .account_usage(goal, 150, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), true)) => snap,
        other => panic!("account_usage 必须命中并写入：{other:?}"),
    };
    assert_eq!(
        limited.status, "budget_limited",
        "超预算切入 budget_limited"
    );

    // budget_limited 不被 paused/blocked 覆盖（预算优先）
    match store
        .update(goal, None, Some(GoalStatus::Paused), None, None)
        .await
    {
        Ok(Some(snap)) => assert_eq!(snap.status, "budget_limited", "paused 不生效"),
        other => panic!("update 失败：{other:?}"),
    }
    match store
        .update(goal, None, Some(GoalStatus::Blocked), None, None)
        .await
    {
        Ok(Some(snap)) => assert_eq!(snap.status, "budget_limited", "blocked 不生效"),
        other => panic!("update 失败：{other:?}"),
    }

    // 请求 active + 预算上调 → 生效（预算仍超限时会被回落臂拦回，见回落测试）
    match store
        .update(goal, None, Some(GoalStatus::Active), Some(500), None)
        .await
    {
        Ok(Some(snap)) => {
            assert_eq!(snap.status, "active", "预算充足时请求 active 生效");
            assert_eq!(snap.token_budget, Some(500), "token_budget 已上调");
        }
        other => panic!("update 失败：{other:?}"),
    }
}

#[tokio::test]
async fn update_active_over_budget_falls_back() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "回落目标", Some(100)).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);
    // tokens_used=90（active，未超预算）
    match store
        .account_usage(goal, 90, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), true)) => assert_eq!(snap.status, "active", "未超预算保持 active"),
        other => panic!("account_usage 失败：{other:?}"),
    }

    // 预算下调至 50（tokens_used 90 ≥ 50）且请求保持 active → 立即回落 budget_limited
    match store
        .update(goal, None, Some(GoalStatus::Active), Some(50), None)
        .await
    {
        Ok(Some(snap)) => assert_eq!(
            snap.status, "budget_limited",
            "超预算的 active 请求立即回落"
        ),
        other => panic!("update 失败：{other:?}"),
    }

    // 预算耗尽不能靠 resume 洗回 active：预算不变请求 active 仍被拦回
    match store
        .update(goal, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(snap)) => assert_eq!(snap.status, "budget_limited", "预算耗尽时 resume 不生效"),
        other => panic!("update 失败：{other:?}"),
    }
}

#[tokio::test]
async fn update_resume_clears_pause_reason() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "审批目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);
    match store
        .pause_for_approval(goal, "等审批：rm -rf /tmp/x")
        .await
    {
        Ok(Some(snap)) => {
            assert_eq!(snap.status, "paused");
            assert_eq!(snap.pause_reason.as_deref(), Some("等审批：rm -rf /tmp/x"));
        }
        other => panic!("pause_for_approval 失败：{other:?}"),
    }

    // 恢复 active 清空 pause_reason
    match store
        .update(goal, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(snap)) => {
            assert_eq!(snap.status, "active");
            assert_eq!(snap.pause_reason, None, "恢复 active 必须清空 pause_reason");
        }
        other => panic!("update 失败：{other:?}"),
    }

    // 请求 paused 时 pause_reason 保留（不重写为空）
    match store.pause_for_approval(goal, "新原因").await {
        Ok(Some(snap)) => assert_eq!(snap.pause_reason.as_deref(), Some("新原因")),
        other => panic!("pause_for_approval 失败：{other:?}"),
    }
    match store
        .update(goal, None, Some(GoalStatus::Paused), None, None)
        .await
    {
        Ok(Some(snap)) => {
            assert_eq!(snap.status, "paused", "已是 paused，请求 paused 保持");
            assert_eq!(
                snap.pause_reason.as_deref(),
                Some("新原因"),
                "请求 paused 时 pause_reason 保留"
            );
        }
        other => panic!("update 失败：{other:?}"),
    }
}

// ---------- pause（CASE ②）----------

#[tokio::test]
async fn pause_if_active_only_touches_active() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "暂停目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // active → paused 成功
    match store.pause_if_active(goal).await {
        Ok(Some(snap)) => assert_eq!(snap.status, "paused"),
        other => panic!("active 行 pause_if_active 必须命中：{other:?}"),
    }

    // 已 paused → no-op 返回 None
    match store.pause_if_active(goal).await {
        Ok(None) => {}
        other => panic!("已 paused 必须 no-op 返回 None：{other:?}"),
    }

    // complete → no-op 返回 None
    match store
        .update(goal, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(snap)) => assert_eq!(snap.status, "active"),
        other => panic!("update 失败：{other:?}"),
    }
    match store
        .update(goal, None, Some(GoalStatus::Complete), None, None)
        .await
    {
        Ok(Some(_)) => {}
        other => panic!("转 complete 失败：{other:?}"),
    }
    match store.pause_if_active(goal).await {
        Ok(None) => {}
        other => panic!("complete 行必须 no-op 返回 None：{other:?}"),
    }

    // 不存在的 goal → None
    match store.pause_if_active(Uuid::now_v7()).await {
        Ok(None) => {}
        other => panic!("不存在的 goal 必须 None：{other:?}"),
    }
}

#[tokio::test]
async fn pause_for_approval_records_reason_noop_on_repeat() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "审批暂停目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // active → paused + 原因
    match store.pause_for_approval(goal, "等审批：deploy prod").await {
        Ok(Some(snap)) => {
            assert_eq!(snap.status, "paused");
            assert_eq!(snap.pause_reason.as_deref(), Some("等审批：deploy prod"));
        }
        other => panic!("pause_for_approval 必须命中：{other:?}"),
    }

    // 重复触发 no-op：reason 不变不重写
    match store.pause_for_approval(goal, "第二次命令").await {
        Ok(None) => {}
        other => panic!("重复触发必须 no-op 返回 None：{other:?}"),
    }
    match store.get(goal).await {
        Ok(Some(snap)) => assert_eq!(
            snap.pause_reason.as_deref(),
            Some("等审批：deploy prod"),
            "重复触发不得重写 reason"
        ),
        other => panic!("get 失败：{other:?}"),
    }

    // 超 2048 字符的 reason 截断落库（pause_reason 列宽上限），不报错不阻塞审批链路
    match store
        .update(goal, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(_)) => {}
        other => panic!("恢复 active 失败：{other:?}"),
    }
    let long_reason = "命令".repeat(2000);
    match store.pause_for_approval(goal, &long_reason).await {
        Ok(Some(snap)) => assert_eq!(
            snap.pause_reason
                .as_deref()
                .map(str::chars)
                .map(|c| c.count()),
            Some(2048),
            "超长 reason 截断至列宽 2048 字符"
        ),
        other => panic!("超长 reason 必须截断而非报错：{other:?}"),
    }
}

// ---------- account_usage（CASE ③）----------

#[tokio::test]
async fn account_usage_active_only_mode() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "记账目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // paused 行：ActiveOnly 不累加（unchanged=false 语义），返回当前快照
    match store.pause_if_active(goal).await {
        Ok(Some(_)) => {}
        other => panic!("pause 失败：{other:?}"),
    }
    match store
        .account_usage(goal, 50, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(!changed, "paused 行不得累加（unchanged）");
            assert_eq!(snap.tokens_used, 0, "paused 行 tokens_used 不动");
            assert_eq!(snap.status, "paused");
        }
        other => panic!("account_usage 必须返回快照：{other:?}"),
    }

    // active 行：正常累加
    match store
        .update(goal, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(_)) => {}
        other => panic!("恢复 active 失败：{other:?}"),
    }
    match store
        .account_usage(goal, 50, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(changed, "active 行必须写入");
            assert_eq!(snap.tokens_used, 50, "累加一次");
        }
        other => panic!("account_usage 失败：{other:?}"),
    }
    // 负增量被钳制为 0（口径：只增不减）
    match store
        .account_usage(goal, -7, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(!changed, "零增量不写入（unchanged）");
            assert_eq!(snap.tokens_used, 50, "负增量钳制后不累加");
        }
        other => panic!("account_usage 失败：{other:?}"),
    }
}

#[tokio::test]
async fn account_usage_atomic_budget_limited() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store
        .create(tenant, session, "原子记账目标", Some(100))
        .await
    {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // 单条 UPDATE 内：累加与 budget_limited 切换原子完成——返回快照
    // status==budget_limited 且 tokens_used 已含本次 delta
    match store
        .account_usage(goal, 150, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(changed);
            assert_eq!(snap.status, "budget_limited", "记账与预算切换同条语句原子");
            assert_eq!(snap.tokens_used, 150, "tokens_used 已含本次 delta");
        }
        other => panic!("account_usage 失败：{other:?}"),
    }
}

#[tokio::test]
async fn account_usage_cas_guard() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "CAS 目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // expected_goal_id 不匹配 → CAS 拦截，返回快照与 false
    let other_id = Uuid::now_v7().to_string();
    match store
        .account_usage(goal, 50, AccountingMode::ActiveOnly, Some(&other_id))
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(!changed, "CAS 不匹配必须拦截写入");
            assert_eq!(snap.tokens_used, 0, "拦截后 tokens_used 不动");
        }
        other => panic!("account_usage 必须返回快照：{other:?}"),
    }

    // 匹配的 expected_goal_id → 正常写入
    let goal_str = snap.goal_id;
    match store
        .account_usage(goal, 30, AccountingMode::ActiveOnly, Some(&goal_str))
        .await
    {
        Ok((Some(snap), changed)) => {
            assert!(changed, "CAS 匹配必须写入");
            assert_eq!(snap.tokens_used, 30);
        }
        other => panic!("account_usage 失败：{other:?}"),
    }
}

// ---------- record_run_outcome（CASE ④）----------

#[tokio::test]
async fn record_run_outcome_counter_semantics() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "连击目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // active + 无进展 → 连击 +1
    match store.record_run_outcome(goal, false).await {
        Ok(Some(snap)) => assert_eq!(snap.consecutive_empty_runs, 1, "无进展连击 +1"),
        other => panic!("record_run_outcome 失败：{other:?}"),
    }
    match store.record_run_outcome(goal, false).await {
        Ok(Some(snap)) => assert_eq!(snap.consecutive_empty_runs, 2),
        other => panic!("record_run_outcome 失败：{other:?}"),
    }

    // 有进展 → 清零
    match store.record_run_outcome(goal, true).await {
        Ok(Some(snap)) => assert_eq!(snap.consecutive_empty_runs, 0, "有进展清零"),
        other => panic!("record_run_outcome 失败：{other:?}"),
    }

    // 非 active 不动：连击 1 后 pause，再记无进展仍为 1
    match store.record_run_outcome(goal, false).await {
        Ok(Some(snap)) => assert_eq!(snap.consecutive_empty_runs, 1),
        other => panic!("record_run_outcome 失败：{other:?}"),
    }
    match store.pause_if_active(goal).await {
        Ok(Some(_)) => {}
        other => panic!("pause 失败：{other:?}"),
    }
    match store.record_run_outcome(goal, false).await {
        Ok(Some(snap)) => assert_eq!(snap.consecutive_empty_runs, 1, "非 active 计数不动"),
        other => panic!("record_run_outcome 失败：{other:?}"),
    }

    // 不存在的 goal → None
    match store.record_run_outcome(Uuid::now_v7(), false).await {
        Ok(None) => {}
        other => panic!("不存在的 goal 必须 None：{other:?}"),
    }
}

// ---------- bump_run_seq ----------

#[tokio::test]
async fn bump_run_seq_only_active() {
    let (store, session) = setup(SESSION_A).await;
    let tenant = uid(TENANT);
    let snap = match store.create(tenant, session, "续跑目标", None).await {
        Ok(snap) => snap,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal = goal_uid(&snap);

    // active：+1 返回新值
    match store.bump_run_seq(goal).await {
        Ok(Some(1)) => {}
        other => panic!("active 首次 bump 必须返回 1：{other:?}"),
    }
    match store.bump_run_seq(goal).await {
        Ok(Some(2)) => {}
        other => panic!("active 二次 bump 必须返回 2：{other:?}"),
    }

    // paused：None（run_seq 不动）
    match store.pause_if_active(goal).await {
        Ok(Some(_)) => {}
        other => panic!("pause 失败：{other:?}"),
    }
    match store.bump_run_seq(goal).await {
        Ok(None) => {}
        other => panic!("paused 行 bump 必须 None：{other:?}"),
    }
    match store.get(goal).await {
        Ok(Some(snap)) => assert_eq!(snap.run_seq, 2, "paused 行 run_seq 不动"),
        other => panic!("get 失败：{other:?}"),
    }
}

// ---------- 引用测试（B/C 会话仅防误用同会话断言遗漏；保持夹具常量被消费）----------

#[tokio::test]
async fn get_missing_returns_none() {
    let (store, _session_b) = setup(SESSION_B).await;
    match store.get(Uuid::now_v7()).await {
        Ok(None) => {}
        other => panic!("不存在的 goal 必须 None：{other:?}"),
    }
    match store.get_for_session(uid(TENANT), uid(SESSION_C)).await {
        Ok(None) => {}
        other => panic!("无 goal 的会话必须 None：{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 活跃段结账（追加批 2：GoalBar 已用时长精确计量）
// ---------------------------------------------------------------------------

/// create 即起段：快照 time_used_seconds ≥ 0、pause 结账后 active_since 清空、
/// 真实等待 1.1s 后暂停结账累计 ≥ 1 秒（活跃段精确计量 vs createdAt 近似的
/// 分界——暂停期不再增长）。
#[tokio::test]
async fn active_time_settles_on_pause_and_restarts_on_resume() {
    let (store, session) = setup("goal-time-settle").await;
    let snap = match store
        .create(uid(TENANT), session, "时长计量目标", None)
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal_id = uid(&snap.goal_id);
    // 新目标活跃段开跑：time_used_seconds 从 0 起算（在途段 <1s）
    if snap.time_used_seconds > 1 {
        panic!("新建目标活跃段应接近 0，实际 {}", snap.time_used_seconds);
    }
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // 暂停 → 结账（累计段 ≥1s）+ 清在途段
    let paused = match store.pause_if_active(goal_id).await {
        Ok(Some(s)) => s,
        other => panic!("pause_if_active 应命中，实际 {other:?}"),
    };
    if paused.time_used_seconds < 1 {
        panic!(
            "暂停结账应累计 ≥1s 活跃段，实际 {}",
            paused.time_used_seconds
        );
    }
    // 暂停期时长冻结（在途段已清）：读回快照稳定
    let frozen = match store.get(goal_id).await {
        Ok(Some(s)) => s,
        other => panic!("get 应命中，实际 {other:?}"),
    };
    if frozen.time_used_seconds != paused.time_used_seconds {
        panic!(
            "暂停期时长应冻结（{} != {}）",
            frozen.time_used_seconds, paused.time_used_seconds
        );
    }
    // resume → 重新起段（从累计段续显）
    let resumed = match store
        .update(goal_id, None, Some(GoalStatus::Active), None, None)
        .await
    {
        Ok(Some(s)) => s,
        other => panic!("resume 应命中，实际 {other:?}"),
    };
    if resumed.time_used_seconds < paused.time_used_seconds {
        panic!(
            "resume 后时长应保持累计段不回退（{} < {}）",
            resumed.time_used_seconds, paused.time_used_seconds
        );
    }
    // 再次暂停：累计段续加 ≥1s
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let paused2 = match store.pause_if_active(goal_id).await {
        Ok(Some(s)) => s,
        other => panic!("二次 pause 应命中，实际 {other:?}"),
    };
    if paused2.time_used_seconds < resumed.time_used_seconds + 1 {
        panic!(
            "二次结账应累计续段（{} < {} + 1）",
            paused2.time_used_seconds, resumed.time_used_seconds
        );
    }
}

/// complete 冻结路径的结账：active → complete（update status=complete）结账
/// 在途段且不再增长（终态冻结语义覆盖时长面）。
#[tokio::test]
async fn active_time_settles_on_complete() {
    let (store, session) = setup("goal-time-complete").await;
    let snap = match store
        .create(uid(TENANT), session, "完成即结账目标", None)
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal_id = uid(&snap.goal_id);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let completed = match store
        .update(goal_id, None, Some(GoalStatus::Complete), None, None)
        .await
    {
        Ok(Some(s)) => s,
        other => panic!("complete 应命中，实际 {other:?}"),
    };
    if completed.status != "complete" {
        panic!("应落 complete，实际 {}", completed.status);
    }
    if completed.time_used_seconds < 1 {
        panic!(
            "complete 结账应累计 ≥1s，实际 {}",
            completed.time_used_seconds
        );
    }
    // 终态读回稳定（无在途段）
    let frozen = match store.get(goal_id).await {
        Ok(Some(s)) => s,
        other => panic!("get 应命中，实际 {other:?}"),
    };
    if frozen.time_used_seconds != completed.time_used_seconds {
        panic!(
            "终态时长应冻结（{} != {}）",
            frozen.time_used_seconds, completed.time_used_seconds
        );
    }
}

/// 记账触顶 budget_limited 的结账：active → budget_limited 同样离开活跃段。
#[tokio::test]
async fn active_time_settles_on_budget_limited() {
    let (store, session) = setup("goal-time-budget").await;
    let snap = match store
        .create(uid(TENANT), session, "预算触顶结账目标", Some(50))
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("create 失败：{e:?}"),
    };
    let goal_id = uid(&snap.goal_id);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let (_, changed) = match store
        .account_usage(goal_id, 80, AccountingMode::ActiveOnly, None)
        .await
    {
        Ok(v) => v,
        Err(e) => panic!("account_usage 失败：{e:?}"),
    };
    if !changed {
        panic!("记账触顶应有写入");
    }
    let limited = match store.get(goal_id).await {
        Ok(Some(s)) => s,
        other => panic!("get 应命中，实际 {other:?}"),
    };
    if limited.status != "budget_limited" {
        panic!("应落 budget_limited，实际 {}", limited.status);
    }
    if limited.time_used_seconds < 1 {
        panic!("预算触顶结账应累计 ≥1s，实际 {}", limited.time_used_seconds);
    }
}
