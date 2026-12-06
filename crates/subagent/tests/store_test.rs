//! LaunchStore 集成测试（subagent P3 T1）：行 roundtrip / start_key 幂等 /
//! scope 隔离与 created_at 升序 / 删除。
//! 夹具沿 goal store_test 惯例：`Database::test_sqlite()` 临时文件 SQLite + 全表迁移。
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok / is_err，禁 unwrap/expect。
use adk_core::subagent::{SubagentLaunch, SubagentMode, SubagentParent};
use chrono::{DateTime, TimeZone, Utc};
use subagent::{LaunchRow, LaunchStore, launch_to_row, row_to_launch};
use uuid::Uuid;

/// 测试固定租户（各测试独立 db 文件，同库内唯一）。
const TENANT: &str = "11111111-1111-1111-1111-111111111111";

/// 字符串转 Uuid（测试常量恒合法；解析失败返回 nil uuid 会让后续断言可见地失败）。
fn uid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_default()
}

/// 临时文件 SQLite + 全表迁移夹具（goal store_test 同款；launches 表无 FK，无需 seed 父行）。
async fn setup() -> LaunchStore {
    let db = match db_core::Database::test_sqlite().await {
        Ok(db) => db,
        Err(e) => panic!("夹具失败：{e:?}"),
    };
    if let Err(e) = db_migration::migrate(&db).await {
        panic!("迁移失败：{e:?}");
    }
    LaunchStore::new(db)
}

/// AppResult 展开辅助（panic! 形态，规避 clippy unwrap_used deny；Debug 打印带细节）。
fn must<T>(r: util::AppResult<T>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what} 失败: {e:?}"),
    }
}

/// 样本 launch：parent 带 run_id/target 明细（非 new 默认形态，验证 JSON 列无损 roundtrip）。
fn sample_launch(id: &str, parent_session: Uuid, task: &str) -> SubagentLaunch {
    let parent = SubagentParent::new("support", "user-1", parent_session.to_string(), "lead")
        .with_run_id("run-7")
        .with_target("root");
    SubagentLaunch::new(id, "triage", "researcher", parent, task)
}

/// 经 serde 通道附加 start_key（`SubagentLaunch` non_exhaustive 无 setter——
/// 框架公开 Deserialize 即构造通道；字段名 camelCase 与锁定源码 serde 形态一致）。
fn with_start_key(launch: &SubagentLaunch, key: &str) -> SubagentLaunch {
    let mut value = match serde_json::to_value(launch) {
        Ok(v) => v,
        Err(e) => panic!("样本序列化失败：{e}"),
    };
    value["startKey"] = serde_json::Value::String(key.to_string());
    match serde_json::from_value(value) {
        Ok(l) => l,
        Err(e) => panic!("样本 start_key 注入失败：{e}"),
    }
}

/// 固定时间戳（RFC3339 → UTC；list 排序断言用）。
fn at(secs_past_midnight: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 6, 0, 0, 0)
        .single()
        .map(|t| t + chrono::Duration::seconds(i64::from(secs_past_midnight)))
        .unwrap_or_default()
}

/// 直接构造登记行（LaunchRow 为本 crate 公开类型；created_at 显式注入保证排序可断言）。
fn row_at(
    id: &str,
    parent_session: Uuid,
    created_at: DateTime<Utc>,
    start_key: Option<&str>,
) -> LaunchRow {
    LaunchRow {
        id: id.to_string(),
        tenant_id: uid(TENANT),
        parent_session_id: parent_session,
        name: "triage".into(),
        target: "researcher".into(),
        parent: SubagentParent::new("support", "user-1", parent_session.to_string(), "lead"),
        mode: SubagentMode::Fresh,
        depth: 1,
        notify_parent: true,
        task: "任务样本".into(),
        start_key: start_key.map(Into::into),
        created_at,
        fork_src_ordinal: None,
    }
}

/// 用例 1：insert 全字段行 → get 回读 → row_to_launch 与原 launch 全等
/// （含 parent 明细 JSON 往返；session_id()=="subagent-{id}" 形态保持）。
#[tokio::test]
async fn insert_and_get_launch_roundtrip() {
    let store = setup().await;
    let parent_session = Uuid::now_v7();
    let launch = sample_launch("sa-r1", parent_session, "roundtrip 任务");
    let row = must(launch_to_row(&launch, uid(TENANT)), "launch_to_row");
    let inserted = must(store.insert(&row).await, "insert");
    assert_eq!(inserted, row.id, "新插入应返回行 id");

    let got = match must(store.get(&row.id).await, "get") {
        Some(r) => r,
        None => panic!("get 回读应命中"),
    };
    assert_eq!(got.id, "sa-r1");
    assert_eq!(got.parent_session_id, parent_session);
    assert_eq!(got.tenant_id, uid(TENANT));
    assert_eq!(got.mode, SubagentMode::Fresh);
    assert_eq!(got.depth, 1);
    assert!(got.notify_parent);
    assert_eq!(got.start_key, None);
    assert_eq!(got.parent.session_id, parent_session.to_string());
    assert_eq!(got.parent.run_id.as_deref(), Some("run-7"));

    let back = must(row_to_launch(&got), "row_to_launch");
    assert_eq!(back, launch, "行往返应与原 launch 全等（parent 无损）");
    assert_eq!(
        back.session_id(),
        "subagent-sa-r1",
        "session_id 形态应保持 subagent-{{id}}"
    );
}

/// 用例 2：同 start_key 二次 insert → 返回首条 id、表内单行（start 幂等数据面）。
#[tokio::test]
async fn insert_duplicate_start_key_returns_existing() {
    let store = setup().await;
    let parent_session = Uuid::now_v7();
    let l1 = with_start_key(&sample_launch("sa-a", parent_session, "首次"), "key-1");
    let r1 = must(launch_to_row(&l1, uid(TENANT)), "row1 构造");
    let first = must(store.insert(&r1).await, "首次 insert");
    assert_eq!(first, "sa-a");

    // 重放：同 start_key 不同 id（crash replay 形态）
    let l2 = with_start_key(&sample_launch("sa-b", parent_session, "重放"), "key-1");
    let r2 = must(launch_to_row(&l2, uid(TENANT)), "row2 构造");
    let second = must(store.insert(&r2).await, "重放 insert");
    assert_eq!(second, first, "start_key 冲突应返回既有 id");
    assert_ne!(second, "sa-b", "重放不得以新 id 落库");

    let rows = must(store.list_by_parent(parent_session).await, "list 回读");
    assert_eq!(rows.len(), 1, "同 start_key 二次 insert 表内应单行");
    assert_eq!(rows[0].id, "sa-a", "保留的应是首条登记");
}

/// 用例 3：两个父会话各 2 launch → 各自 list 只含本会话两条且 created_at 升序（scope 隔离）。
#[tokio::test]
async fn list_by_parent_ordered_and_scoped() {
    let store = setup().await;
    let ps_a = Uuid::now_v7();
    let ps_b = Uuid::now_v7();
    // 父 A：t1 < t2；父 B：t3（乱序插入验证排序，不依赖插入次序）
    let rows = [
        row_at("sa-a2", ps_a, at(20), None),
        row_at("sa-a1", ps_a, at(10), None),
        row_at("sa-b1", ps_b, at(15), None),
    ];
    for r in &rows {
        must(store.insert(r).await, "insert 样本");
    }

    let list_a = must(store.list_by_parent(ps_a).await, "list A");
    assert_eq!(list_a.len(), 2, "父 A 列表只含本会话两条");
    assert_eq!(
        [list_a[0].id.as_str(), list_a[1].id.as_str()],
        ["sa-a1", "sa-a2"],
        "created_at 升序"
    );
    let list_b = must(store.list_by_parent(ps_b).await, "list B");
    assert_eq!(list_b.len(), 1, "父 B 列表只含本会话行");
    assert_eq!(list_b[0].id, "sa-b1");
    // 空会话 → 空列表
    assert!(
        must(store.list_by_parent(Uuid::now_v7()).await, "list 空会话").is_empty(),
        "无登记会话应返回空列表"
    );
}

/// 用例 4：delete 后 get None（登记清理数据面）。
#[tokio::test]
async fn delete_launch_removes_row() {
    let store = setup().await;
    let parent_session = Uuid::now_v7();
    let row = row_at("sa-del", parent_session, at(1), None);
    must(store.insert(&row).await, "insert");
    assert!(must(store.get("sa-del").await, "get 删除前").is_some());
    must(store.delete("sa-del").await, "delete");
    assert!(
        must(store.get("sa-del").await, "get 删除后").is_none(),
        "删除后 get 应返回 None"
    );
    assert!(
        must(store.list_by_parent(parent_session).await, "list 删除后").is_empty(),
        "删除后父会话列表应为空"
    );
}

/// 用例 5：fork_src_ordinal roundtrip——带 Some(42) 的 fork 登记行 insert → get
/// 回读 Some(42)（fork 复制点上界数据面）；fresh 行（launch_to_row 产出恒 None，
/// host fork 分支后置赋值前的默认态）→ get 回读 None。
#[tokio::test]
async fn fork_src_ordinal_roundtrip() {
    let store = setup().await;
    let parent_session = Uuid::now_v7();
    // fork 登记行：复制点上界 = 父会话 ordinal 口径（样本 42）
    let mut forked = row_at("sa-fork", parent_session, at(5), None);
    forked.fork_src_ordinal = Some(42);
    must(store.insert(&forked).await, "insert fork 行");
    let got = match must(store.get("sa-fork").await, "get fork 行") {
        Some(r) => r,
        None => panic!("fork 行 get 回读应命中"),
    };
    assert_eq!(
        got.fork_src_ordinal,
        Some(42),
        "fork 复制点上界应回读 Some(42)"
    );

    // fresh 行：launch_to_row 产出行 fork_src_ordinal 恒 None（签名不变裁定）
    let launch = sample_launch("sa-fresh", parent_session, "fresh 任务");
    let fresh = must(launch_to_row(&launch, uid(TENANT)), "fresh 行构造");
    assert_eq!(
        fresh.fork_src_ordinal, None,
        "launch_to_row 产出行应恒 None（host fork 分支后置赋值）"
    );
    must(store.insert(&fresh).await, "insert fresh 行");
    let got_fresh = match must(store.get("sa-fresh").await, "get fresh 行") {
        Some(r) => r,
        None => panic!("fresh 行 get 回读应命中"),
    };
    assert_eq!(got_fresh.fork_src_ordinal, None, "fresh 行回读应为 None");
}

/// 用例 6：fresh 默认路径零回归——既有 12 列全字段 roundtrip 不受
/// fork_src_ordinal 新列影响（INSERT 列扩位后 None 默认路径全绿）。
#[tokio::test]
async fn insert_cols_count_unchanged_for_fresh() {
    let store = setup().await;
    let parent_session = Uuid::now_v7();
    let launch = sample_launch("sa-reg", parent_session, "回归任务");
    let row = must(launch_to_row(&launch, uid(TENANT)), "launch_to_row");
    let inserted = must(store.insert(&row).await, "insert");
    assert_eq!(inserted, "sa-reg");
    let got = match must(store.get("sa-reg").await, "get") {
        Some(r) => r,
        None => panic!("get 回读应命中"),
    };
    assert_eq!(got.fork_src_ordinal, None);
    assert_eq!(got.mode, SubagentMode::Fresh);
    assert_eq!(got.task, "回归任务");
    assert_eq!(got.parent.run_id.as_deref(), Some("run-7"));
    let back = must(row_to_launch(&got), "row_to_launch");
    assert_eq!(back, launch, "fresh 路径全字段往返不受新列影响");
}
