//! 子代理快照统计开销基准（Q3）：SubagentRecord 不落表——get/list 每次经
//! `RunFilter.session_id("subagent-{id}")` 全量拉 runs 现算（from_runs 派生），
//! 开销随轮数线性增长。本文件以计时断言锁定上界（轻量基准——非 criterion 级
//! 精度，防"派生查询劣化到秒级"的回归；真实值本地毫秒级）：
//!
//! 1. get 单臂：1 launch × 100 runs（长任务子代理的轮数量级）→ 快照派生在
//!    上界内完成，runs 计数正确（数据面与开销面双断言）；
//! 2. list 多臂：8 launch × 12 runs = 96 runs → list 全量派生（每 launch 一次
//!    runs 查询的 N+1 形态）在上界内完成。
//!
//! 上界口径：本地 SQLite 单机毫秒级完成，上界取数量级余量（1.5s/条）——只在
//! 形态劣化（误引入逐 run 单查/全表扫描放大）时爆界，机器抖动不误报。
//!
//! 夹具沿 host_test 形态（业务库 launches + 独立文件 runs + host 全参装配）；
//! runs 直接 enqueue（Queued 形态——from_runs 的 runs 计数只看行存在性，终态
//! 非断言面，省 claim/finish 的准备期开销）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or 系，禁 unwrap/expect（clippy deny）。
use std::sync::Arc;
use std::time::{Duration, Instant};

use adk_core::subagent::{
    SubagentHost, SubagentLaunch, SubagentParent, SubagentScope, SubagentStatus,
};
use adk_core::{DurableRunStore, NewRun};
use config::StorageSection;
use config::SubagentSection;
use sea_orm::ConnectionTrait as _;
use subagent::host::{PlatformSubagentHost, SessionSteerer, SteerAttempt, SubagentEventSink};
use subagent::{LaunchStore, launch_to_row};
use uuid::Uuid;

const TENANT: &str = "22222222-2222-2222-2222-222222222222";
const USER: &str = "33333333-3333-3333-3333-333333333333";
const QUEUE: &str = "subagent-bench-q";

/// 单臂计时上界（秒级余量——真实值毫秒级；爆界 = 派生形态劣化）。
const GET_BOUND: Duration = Duration::from_millis(1_500);

fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// noop steerer（基准不起 run——steer_if_active 不可达）。
struct NoopSteerer;

#[async_trait::async_trait]
impl SessionSteerer for NoopSteerer {
    async fn steer_if_active(
        &self,
        _app_name: &str,
        _user_id: &str,
        _session_id: &str,
        _message: &str,
    ) -> SteerAttempt {
        SteerAttempt::NoActiveRun
    }
}

/// noop sink（事件面非断言对象）。
struct NoopSink;

impl SubagentEventSink for NoopSink {
    fn on_started(&self, _record: &adk_core::subagent::SubagentRecord) {}
    fn on_running(&self, _record: &adk_core::subagent::SubagentRecord) {}
    fn on_waiting(&self, _record: &adk_core::subagent::SubagentRecord) {}
    fn on_finished(&self, _record: &adk_core::subagent::SubagentRecord) {}
}

struct Fixture {
    host: PlatformSubagentHost,
    runs: Arc<adk_session::SqliteRunStore>,
    launches: Arc<LaunchStore>,
    tenant: Uuid,
    user: Uuid,
    parent_session: Uuid,
}

async fn fixture() -> Fixture {
    let db = match db_core::Database::test_sqlite().await {
        Ok(db) => db,
        Err(e) => panic!("夹具失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("业务库迁移失败：{e}");
    }
    // 种子行（sessions 归属校验依赖——host_test 同款）
    let (tenant, user) = (uid(TENANT), uid(USER));
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("bench-tenant".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(user)),
                sea_orm::Value::String(Some("bench-user".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("基准用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
    ] {
        if db
            .conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await
            .is_err()
        {
            panic!("种子行写入失败");
        }
    }
    let root = std::env::temp_dir().join(format!("subagent-bench-{}", Uuid::now_v7().simple()));
    if std::fs::create_dir_all(&root).is_err() {
        panic!("临时目录创建失败");
    }
    let storage_cfg = StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    };
    let objects = match transcript::storage::ObjectStorage::new(&storage_cfg) {
        Ok(s) => s,
        Err(e) => panic!("对象存储构造失败：{e}"),
    };
    let sessions = Arc::new(session::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    let file = std::env::temp_dir().join(format!(
        "subagent-bench-runs-{}.db",
        Uuid::now_v7().simple()
    ));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let runs = match adk_session::SqliteRunStore::new(&url).await {
        Ok(s) => s,
        Err(e) => panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message),
    };
    if let Err(e) = runs.migrate().await {
        panic!("adk_runs 迁移失败：{} {}", e.code, e.message);
    }
    let runs = Arc::new(runs);
    let launches = Arc::new(LaunchStore::new(db.clone()));
    let transcript = Arc::new(transcript::TranscriptStore::new(
        db.clone(),
        transcript::storage::ObjectStorage::new(&storage_cfg)
            .unwrap_or_else(|e| panic!("对象存储失败：{e}")),
    ));
    let host = PlatformSubagentHost::new(
        runs.clone() as Arc<dyn DurableRunStore>,
        transcript,
        sessions.clone() as Arc<dyn adk_session::SessionService>,
        launches.clone(),
        SubagentSection::default(),
        Arc::new(NoopSteerer) as Arc<dyn SessionSteerer>,
        Arc::new(NoopSink) as Arc<dyn SubagentEventSink>,
        subagent::BlockingConfig::default(),
        Arc::new(subagent::BlockWaitRegistry::new()),
    );
    Fixture {
        host,
        runs,
        launches,
        tenant,
        user,
        parent_session: Uuid::now_v7(),
    }
}

fn scope(fx: &Fixture) -> SubagentScope {
    SubagentScope::new(
        fx.tenant.to_string(),
        fx.user.to_string(),
        fx.parent_session.to_string(),
    )
}

/// 造 launch 行 + session 下 N 条 runs（Queued——from_runs 计数面）。
async fn seed_child(fx: &Fixture, id: &str, runs_count: usize) {
    let launch = SubagentLaunch::new(
        id,
        "tri",
        "goal",
        SubagentParent::new(
            fx.tenant.to_string(),
            fx.user.to_string(),
            fx.parent_session.to_string(),
            "root",
        ),
        "基准任务",
    );
    let row =
        launch_to_row(&launch, fx.tenant).unwrap_or_else(|e| panic!("launch_to_row 失败：{e}"));
    fx.launches
        .insert(&row)
        .await
        .unwrap_or_else(|e| panic!("launch 入库失败：{e}"));
    let child_session = format!("subagent-{id}");
    for i in 0..runs_count {
        let run = NewRun::new(
            QUEUE,
            fx.tenant.to_string(),
            fx.user.to_string(),
            "goal",
            serde_json::json!({ "text": format!("轮次 {i}"), "source": "subagent" }),
        )
        .with_session_id(child_session.clone());
        if let Err(e) = (fx.runs.clone() as Arc<dyn DurableRunStore>)
            .enqueue(run)
            .await
        {
            panic!("run {i} 入库失败：{} {}", e.code, e.message);
        }
    }
}

/// get 单臂：100 runs 全量派生开销上界 + runs 计数正确性。
#[tokio::test]
async fn get_snapshot_derivation_bounded_at_100_runs() {
    let fx = fixture().await;
    seed_child(&fx, "bench-single", 100).await;
    let started = Instant::now();
    let record = match fx.host.get(&scope(&fx), "bench-single").await {
        Ok(r) => r,
        Err(e) => panic!("get 失败：{} {}", e.code, e.message),
    };
    let elapsed = started.elapsed();
    // 数据面：runs 计数 = 全量行数（派生不丢行）
    match record {
        Some(r) if r.runs == 100 => {}
        other => panic!("runs 计数应为 100，实际 {other:?}"),
    }
    // 开销面：全量派生在界内（爆界 = 派生查询形态劣化——逐 run 单查/放大扫描）
    if elapsed > GET_BOUND {
        panic!("100 runs 快照派生耗时 {elapsed:?} 超上界 {GET_BOUND:?}");
    }
}

/// list 多臂：8 launch × 12 runs 的 N+1 派生形态（每 launch 一次 runs 查询）
/// 整体在界内完成。
#[tokio::test]
async fn list_snapshot_derivation_bounded_across_launches() {
    let fx = fixture().await;
    for i in 0..8 {
        seed_child(&fx, &format!("bench-multi-{i}"), 12).await;
    }
    let started = Instant::now();
    let records = match fx.host.list(&scope(&fx)).await {
        Ok(r) => r,
        Err(e) => panic!("list 失败：{} {}", e.code, e.message),
    };
    let elapsed = started.elapsed();
    // 数据面：8 个子代理全部可见（残条为零——每个 launch 均有 runs）
    if records.len() != 8 {
        panic!("list 应返回 8 个子代理，实际 {}", records.len());
    }
    let total_runs: u64 = records.iter().map(|r| u64::from(r.runs)).sum();
    if total_runs != 96 {
        panic!("8 子代理合计 runs 应为 96，实际 {total_runs}");
    }
    if elapsed > GET_BOUND {
        panic!("96 runs（8 launch）list 派生耗时 {elapsed:?} 超上界 {GET_BOUND:?}");
    }
}

/// get 的 Queued 形态锁定（基准的数据面语义注脚）：enqueue 未消费的 runs 也计入
/// 快照 runs 计数——长任务在途轮的 list 计数与 get 同口径（基准上界的断言对象
/// 是这个全量行集的派生开销）。
#[tokio::test]
async fn queued_runs_counted_in_snapshot() {
    let fx = fixture().await;
    seed_child(&fx, "bench-queued", 3).await;
    let record = match fx.host.get(&scope(&fx), "bench-queued").await {
        Ok(r) => r,
        Err(e) => panic!("get 失败：{} {}", e.code, e.message),
    };
    match record {
        Some(r) if r.runs == 3 && r.status == SubagentStatus::Queued => {}
        other => panic!("Queued 形态快照应 runs=3 且 status=Queued，实际 {other:?}"),
    }
}
