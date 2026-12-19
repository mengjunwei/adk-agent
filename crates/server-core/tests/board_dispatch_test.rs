//! board 三态分派器测试（B4-b §9.1）：Running→bus only / Waiting→wake 原语 /
//! 空闲→auto_consume 档分派；BoardMessageArrived 经 bus 可订阅。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{DurableRunStore, NewRun, OnConflict};
use adk_session::SqliteRunStore;
use board::PostDispatchHook;
use bus::EventBus;
use config::AutoConsumeMode;
use sea_orm::{ActiveModelTrait, Set};
use server_core::board_dispatch::{BoardDispatchNotice, BoardDispatcher, ParkedRunWaker};
use uuid::Uuid;
use wire::SseEvent;

/// 临时文件 SqliteRunStore（goal_assembly_test 同款形态）。
async fn sqlite_runs() -> Arc<SqliteRunStore> {
    let file = std::env::temp_dir().join(format!("board-dsp-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    Arc::new(store)
}

/// 假唤醒器：记录调用（分派器不绑死 goal 类型——接口反转断言面）。
#[derive(Default)]
struct FakeWaker {
    calls: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ParkedRunWaker for FakeWaker {
    async fn wake_session_parked(&self, session_id: &str) -> util::AppResult<usize> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(session_id.to_string());
        Ok(1)
    }
}

/// 分派器夹具（与订阅方共享同一内存 pubsub——bus 通知可达性断言前提）。
fn dispatcher(
    runs: Arc<SqliteRunStore>,
    mem: Arc<kv_memory::MemoryPubSub>,
    waker: Arc<FakeWaker>,
    auto: AutoConsumeMode,
) -> BoardDispatcher {
    BoardDispatcher::new(runs, EventBus::new(mem), waker, auto, "tasks", None)
}

/// 通知样本（target/from/channel/preview/depth）。
fn notice(target: Uuid, from: Uuid) -> BoardDispatchNotice {
    BoardDispatchNotice {
        target_session: target,
        from_session: from,
        channel: "general".into(),
        preview: "预览片段".into(),
        chain_depth: 0,
    }
}

/// enqueue 一条带会话并发键的 run（queue 固定 "goals" 形态）。
async fn enqueue_run(runs: &SqliteRunStore, session: Uuid, text: &str) -> String {
    let run = NewRun::new(
        "goals",
        "board-dsp-tenant",
        "board-dsp-user",
        "goal",
        serde_json::json!({ "text": text }),
    )
    .with_session_id(session.to_string())
    .with_concurrency_key(format!("session:{session}"), OnConflict::Enqueue);
    match runs
        .enqueue(run)
        .await
        .unwrap_or_else(|e| panic!("enqueue 失败：{} {}", e.code, e.message))
    {
        adk_core::Enqueued::Created(r) | adk_core::Enqueued::Existing(r) => r.run_id,
        adk_core::Enqueued::Rejected { .. } => panic!("测试单轮不应被并发拒绝"),
    }
}

/// 用例 1：Waiting 停靠轮 → wake 原语被调（目标 session 正确）+ run 可认领。
#[tokio::test]
async fn parked_run_dispatch_wakes_via_waker() {
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = dispatcher(
        runs.clone(),
        mem,
        waker.clone(),
        AutoConsumeMode::NotifyOnly,
    );
    let session = Uuid::now_v7();
    let run_id = enqueue_run(&runs, session, "停靠轮").await;

    // 造停靠：claim → wait(None)（复刻 worker 停靠序列）
    let claimed = runs
        .claim("goals", "dsp-worker", Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("run 应可 claim"));
    runs.wait(&claimed.record.run_id, claimed.epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait 失败：{} {}", e.code, e.message));
    assert_eq!(claimed.record.run_id, run_id);

    let action = dsp.dispatch(notice(session, Uuid::now_v7())).await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::Woken,
        "停靠轮场景应走 wake 分派"
    );
    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(calls.len(), 1, "wake 原语应被调恰 1 次");
    assert_eq!(calls[0], session.to_string(), "唤醒目标应为接收方会话");
    // 注：FakeWaker 只验证分派器→waker 的调用契约；wake 对 store 的真实效果
    // （not_before 置位、可认领）由 goal 侧 approval_mode_test 覆盖。
}

/// 用例 2：Running → bus publish BoardMessageArrived（订阅可收）+ waker 零调用。
#[tokio::test]
async fn running_run_publishes_notice_without_wake() {
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = dispatcher(
        runs.clone(),
        mem.clone(),
        waker.clone(),
        AutoConsumeMode::NotifyOnly,
    );
    let session = Uuid::now_v7();
    let run_id = enqueue_run(&runs, session, "运行中轮").await;

    // 造 Running：claim（lease 有效期内即 Running）
    let claimed = runs
        .claim("goals", "dsp-worker", Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("claim 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("run 应可 claim"));
    assert_eq!(claimed.record.run_id, run_id);

    // 先订阅再分派（bus 通知可收断言——与分派器共享同一 mem 实例）
    let sub_bus = EventBus::new(mem);
    let mut rx = sub_bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let action = dsp.dispatch(notice(session, Uuid::now_v7())).await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::Notified,
        "Running 场景应走 bus 通知"
    );
    {
        let woken_calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            woken_calls.is_empty(),
            "Running 场景不得 wake（run 本身活跃），实际 {:?}",
            woken_calls
        );
    } // guard drop 后再 await（防 await_holding_lock）
    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("2s 内应收到 bus 通知"))
        .unwrap_or_else(|| panic!("bus 通知通道不应关闭"));
    match event {
        SseEvent::BoardMessageArrived {
            from_session,
            channel,
            preview,
        } => {
            assert_eq!(channel, "general");
            assert_eq!(preview, "预览片段");
            assert!(!from_session.is_empty());
        }
        other => panic!("应收到 BoardMessageArrived，实际 {other:?}"),
    }
}

/// 用例 3：空闲 + NotifyOnly → publish + waker 零调用（消费由 drain 兜底）。
#[tokio::test]
async fn idle_notify_only_publishes_without_consume() {
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = dispatcher(
        runs.clone(),
        mem.clone(),
        waker.clone(),
        AutoConsumeMode::NotifyOnly,
    );
    let session = Uuid::now_v7();

    // 先订阅（空闲场景通知也应可达——与分派器共享同一 mem 实例）
    let sub_bus = EventBus::new(mem);
    let mut rx = sub_bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let action = dsp.dispatch(notice(session, Uuid::now_v7())).await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::Notified,
        "空闲 + NotifyOnly 应走 bus 通知"
    );
    {
        let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
        assert!(calls.is_empty(), "空闲场景无停靠轮，waker 零调用");
    } // guard drop 后再 await
    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("2s 内应收到 bus 通知"))
        .unwrap_or_else(|| panic!("bus 通知通道不应关闭"));
    assert!(
        matches!(event, SseEvent::BoardMessageArrived { .. }),
        "空闲通知应为 BoardMessageArrived，实际 {event:?}"
    );
}

/// 用例 4：空闲 + Auto 但身份解析源未装配（db=None）→ 降级 NotifyOnly
///（publish 保留、无 run 入队、无 wake）。
#[tokio::test]
async fn idle_auto_downgrades_to_notify_only() {
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = dispatcher(runs.clone(), mem, waker.clone(), AutoConsumeMode::Auto);
    let session = Uuid::now_v7();

    let action = dsp.dispatch(notice(session, Uuid::now_v7())).await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::Notified,
        "Auto 档身份解析源缺失应降级 NotifyOnly（可观测）"
    );
    // guard 作用域收窄（后续有 await——edition 2024 drop 分析下不得跨 await 持锁）
    {
        let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
        assert!(calls.is_empty(), "降级路径不得 wake");
    }
    // 无 run 入队（RunFilter 全队列查）
    let listed = runs
        .list(adk_core::RunFilter::default())
        .await
        .unwrap_or_default();
    assert!(listed.is_empty(), "降级路径不得 enqueue consume run");
}

// ---------------------------------------------------------------------------
// 用例 5：DispatcherHook 适配层（board::PostDispatchHook → 分派器 fire-and-forget，
// 装配接线形态——server-core serve 段经此 hook 把板投递接到三态分派）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dispatcher_hook_routes_after_post_to_dispatch() {
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dispatcher = Arc::new(server_core::board_dispatch::BoardDispatcher::new(
        runs.clone(),
        EventBus::new(mem.clone()),
        waker.clone(),
        AutoConsumeMode::NotifyOnly,
        "tasks",
        None,
    ));
    let hook = server_core::board_dispatch::DispatcherHook::new(dispatcher);

    // 空闲会话 + NotifyOnly：after_post → 分派 publish（bus 可收）+ waker 零调用
    let session = Uuid::now_v7();
    let sub_bus = EventBus::new(mem);
    let mut rx = sub_bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    // PostDispatchHook 是同步 trait：fire-and-forget spawn——调用后轮询等待分派落地
    hook.after_post(
        &session.to_string(),
        &Uuid::now_v7().to_string(),
        "general",
        "钩子预览",
        0,
    );
    let mut notified = false;
    for _ in 0..200 {
        if tokio::time::timeout(Duration::from_millis(10), rx.recv())
            .await
            .ok()
            .flatten()
            .is_some()
        {
            notified = true;
            break;
        }
    }
    assert!(notified, "hook 调用应触发分派 publish（2s 轮询窗口内可达）");
    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(calls.is_empty(), "空闲 NotifyOnly 场景 hook 不应触发 wake");
}

// ---------------------------------------------------------------------------
// 用例 6/7：Auto 档 consume run（互审契约 2026-12-06 六条）+ 唤醒环上限（§9.2）。
// ---------------------------------------------------------------------------

/// 业务库夹具：test_sqlite + 全表迁移 + seed 租户/用户/会话（身份解析数据源）。
async fn business_db_with_session() -> (db_core::Database, Uuid) {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("test_sqlite 失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let conn = db.conn();
    let now = chrono::Utc::now();
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let tenant_row = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set("board-dsp-t".into()),
        brand_ref: Set(None),
        created_at: Set(now),

        status: Set(1),

        archived_at: Set(None),
    };
    tenant_row
        .insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造租户失败: {e}"));
    let user_row = db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some("board-dsp-user".into())),
        deleted_username: Set(None),
        password_hash: Set("test-hash".into()),
        display_name: Set("board-dsp-user".into()),
        is_platform_admin: Set(false),
        created_at: Set(now),
        deleted_at: Set(None),
        disabled_at: Set(None),
    };
    user_row
        .insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造用户失败: {e}"));
    let session = Uuid::now_v7();
    // 会话自组织基座迁移起归属团队：先补 teams 父行（FK→teams）
    let team = Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("board-dsp-team".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("造团队失败: {e}"));
    // 供应商行（sessions.provider_id 必选语义 FK 父行）
    let provider = Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("board-dsp-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("造供应商失败: {e}"));
    // 默认项目行（sessions.project_id 必选语义 FK 父行）
    let project = Uuid::now_v7();
    db_entities::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(owner),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(conn)
    .await
    .unwrap_or_else(|e| panic!("造项目失败: {e}"));
    let session_row = db_entities::sessions::ActiveModel {
        id: Set(session),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("board 分派测试会话".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        archived_at: Set(None),
    };
    session_row
        .insert(conn)
        .await
        .unwrap_or_else(|e| panic!("造会话失败: {e}"));
    (db, session)
}

/// Auto 档分派器夹具（带业务库身份解析源 + 共享 tasks 队列）。
fn auto_dispatcher(
    runs: Arc<SqliteRunStore>,
    mem: Arc<kv_memory::MemoryPubSub>,
    waker: Arc<FakeWaker>,
    db: db_core::Database,
) -> BoardDispatcher {
    BoardDispatcher::new(
        runs,
        EventBus::new(mem),
        waker,
        AutoConsumeMode::Auto,
        "tasks",
        Some(db),
    )
}

/// 用例 6：空闲 + Auto → consume run 入队（互审契约断言：共享队列 tasks /
/// 身份绑定 app_name=tenant+user_id=owner+session_id / concurrency_key 串行键 /
/// input.source="board" / input.chain_depth 顶层内嵌 / target 仅记录值）。
#[tokio::test]
async fn idle_auto_enqueues_consume_run_with_identity_and_depth() {
    let (db, session) = business_db_with_session().await;
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = auto_dispatcher(runs.clone(), mem, waker.clone(), db);
    let depth: u8 = 3;

    let action = dsp
        .dispatch(notice_with_depth(session, Uuid::now_v7(), depth))
        .await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::AutoConsumed,
        "空闲 + Auto + 身份可得 → consume run 入队"
    );

    // run 断言（tasks 队列恰好 1 条，字段逐一对照互审契约）
    let listed = runs
        .list(adk_core::RunFilter::default().queue("tasks"))
        .await
        .unwrap_or_default();
    assert_eq!(listed.len(), 1, "tasks 队列应恰 1 条 consume run");
    let r = &listed[0];
    assert_eq!(r.target, "board-consume", "target 仅记录值");
    assert_eq!(
        r.session_id.as_deref(),
        Some(session.to_string()).as_deref()
    );
    assert_eq!(
        r.concurrency_key.as_deref(),
        Some(format!("session:{session}")).as_deref(),
        "并发互斥键与 goal 轮同构"
    );
    assert_eq!(
        r.input.get("source").and_then(serde_json::Value::as_str),
        Some("board"),
        "input.source 判别键"
    );
    assert_eq!(
        r.input
            .get("chain_depth")
            .and_then(serde_json::Value::as_u64),
        Some(u64::from(depth)),
        "chain_depth 顶层内嵌位（互审契约锁定）"
    );
    assert!(
        r.input
            .get("text")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "text 消费指令信封在位"
    );
    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(calls.is_empty(), "空闲场景无停靠轮，waker 零调用");
}

/// 用例 7：唤醒环上限——depth 达 MAX_AUTO_WAKE_CHAIN(8) 转 ChainCapped（不
/// enqueue 不 wake，publish 保留）；边界 depth=7 正常入队。
#[tokio::test]
async fn chain_depth_cap_blocks_auto_consume() {
    let (db, session) = business_db_with_session().await;
    let runs = sqlite_runs().await;
    let waker = Arc::new(FakeWaker::default());
    let mem = Arc::new(kv_memory::MemoryPubSub::new(256));
    let dsp = auto_dispatcher(runs.clone(), mem, waker.clone(), db);

    // 边界内：depth=7 正常 AutoConsumed
    let action = dsp
        .dispatch(notice_with_depth(session, Uuid::now_v7(), 7))
        .await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::AutoConsumed,
        "depth=7（<8）应正常入队"
    );

    // 达上限：depth=8 → ChainCapped（无第二条 run、无 wake）
    let action = dsp
        .dispatch(notice_with_depth(session, Uuid::now_v7(), 8))
        .await;
    assert_eq!(
        action,
        server_core::board_dispatch::DispatchAction::ChainCapped,
        "depth=8（达 MAX_AUTO_WAKE_CHAIN）应转纯落板等人工"
    );
    let listed = runs
        .list(adk_core::RunFilter::default().queue("tasks"))
        .await
        .unwrap_or_default();
    assert_eq!(listed.len(), 1, "达上限不得新增 consume run");
    let calls = waker.calls.lock().unwrap_or_else(|e| e.into_inner());
    assert!(calls.is_empty(), "上限路径不得 wake");
}

/// 带深度样本（唤醒环链路计数——consume 轮回复投递时 +1 由调用侧传）。
fn notice_with_depth(target: Uuid, from: Uuid, depth: u8) -> BoardDispatchNotice {
    BoardDispatchNotice {
        target_session: target,
        from_session: from,
        channel: "general".into(),
        preview: "深度样本".into(),
        chain_depth: depth,
    }
}
