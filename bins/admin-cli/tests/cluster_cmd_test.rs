//! 集群子命令测试（P5 直读/直写共享 DB 口径）：成员注册幂等 / 状态视图活性计算 /
//! leave 置 leaving / clap 解析。临时 SQLite 库（test-support 夹具），离线可跑。
use admin_cli::cluster_cmd::{
    AdminClusterCmd, HEARTBEAT_STALE_AFTER_SECS, leave_member, members_view, upsert_members,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

async fn test_db() -> db_core::Database {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e:?}"));
    db
}

fn spec(id: Uuid, addr: &str) -> (Uuid, String) {
    (id, addr.to_string())
}

#[tokio::test]
async fn members_view_reflects_registration_and_liveness() {
    let db = test_db().await;
    // 空表视图：未组建
    let empty = members_view(&db)
        .await
        .unwrap_or_else(|e| panic!("空表视图失败：{e}"));
    assert_eq!(
        empty.get("initialized").and_then(|v| v.as_bool()),
        Some(false),
        "空表必须 initialized=false：{empty}"
    );
    // 注册两个成员（幂等 upsert 数据面）→ initialized=true，心跳新鲜 alive=true
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let n = upsert_members(
        &db,
        &[
            spec(a, "http://10.0.0.1:8080"),
            spec(b, "http://10.0.0.2:8080"),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("注册失败：{e}"));
    assert_eq!(n, 2);
    let view = members_view(&db)
        .await
        .unwrap_or_else(|e| panic!("视图失败：{e}"));
    assert_eq!(
        view.get("initialized").and_then(|v| v.as_bool()),
        Some(true),
        "注册后必须 initialized=true：{view}"
    );
    let members = view
        .get("members")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("members 缺失：{view}"));
    assert_eq!(members.len(), 2, "两个成员都在视图：{view}");
    // 输出按 node_id 排序（稳定口径）
    let ids: Vec<&str> = members
        .iter()
        .map(|m| m.get("node_id").and_then(|v| v.as_str()).unwrap_or(""))
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "成员视图必须按 node_id 排序：{ids:?}");
    for m in members {
        assert_eq!(
            m.get("alive").and_then(|v| v.as_bool()),
            Some(true),
            "新鲜心跳必须 alive=true：{m}"
        );
        assert_eq!(
            m.get("state").and_then(|v| v.as_str()),
            Some("active"),
            "注册即 active：{m}"
        );
    }
    // 心跳回拨超阈值 → alive=false（活性是读取时计算，非写入态）；
    let stale_cutoff =
        chrono::Utc::now() - chrono::Duration::seconds(HEARTBEAT_STALE_AFTER_SECS + 60);
    let row = db_entities::nodes::Entity::find()
        .filter(db_entities::nodes::Column::NodeId.eq(a))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败：{e}"))
        .unwrap_or_else(|| panic!("成员行必须在"));
    let mut am: db_entities::nodes::ActiveModel = row.into();
    am.last_heartbeat_at = Set(stale_cutoff);
    am.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("回拨失败：{e}"));
    let view = members_view(&db)
        .await
        .unwrap_or_else(|e| panic!("视图失败：{e}"));
    let members = view
        .get("members")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("members 缺失：{view}"));
    let stale = members
        .iter()
        .find(|m| m.get("node_id").and_then(|v| v.as_str()) == Some(a.to_string().as_str()))
        .unwrap_or_else(|| panic!("失联成员必须在视图：{view}"));
    assert_eq!(
        stale.get("alive").and_then(|v| v.as_bool()),
        Some(false),
        "超阈值心跳必须 alive=false：{stale}"
    );
    assert_eq!(
        view.get("initialized").and_then(|v| v.as_bool()),
        Some(true),
        "单成员失联不影响 initialized（b 仍活跃）：{view}"
    );
}

#[tokio::test]
async fn upsert_members_is_idempotent() {
    let db = test_db().await;
    let a = Uuid::now_v7();
    upsert_members(&db, &[spec(a, "http://10.0.0.1:8080")])
        .await
        .unwrap_or_else(|e| panic!("首注册失败：{e}"));
    upsert_members(&db, &[spec(a, "http://10.0.0.9:8080")])
        .await
        .unwrap_or_else(|e| panic!("复注册失败：{e}"));
    let rows = db_entities::nodes::Entity::find()
        .all(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询失败：{e}"));
    assert_eq!(rows.len(), 1, "同 UUID 复注册必须更新而非新增：{rows:?}");
    assert_eq!(rows[0].addr, "http://10.0.0.9:8080", "addr 必须被更新");
}

#[tokio::test]
async fn leave_member_flips_state() {
    let db = test_db().await;
    let a = Uuid::now_v7();
    upsert_members(&db, &[spec(a, "http://10.0.0.1:8080")])
        .await
        .unwrap_or_else(|e| panic!("注册失败：{e}"));
    let hit = leave_member(&db, a)
        .await
        .unwrap_or_else(|e| panic!("leave 失败：{e}"));
    assert!(hit, "在册节点 leave 必须命中");
    let view = members_view(&db)
        .await
        .unwrap_or_else(|e| panic!("视图失败：{e}"));
    let m = &view
        .get("members")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("members 缺失：{view}"))[0];
    assert_eq!(
        m.get("state").and_then(|v| v.as_str()),
        Some("leaving"),
        "leave 后 state=leaving：{m}"
    );
    assert_eq!(
        m.get("alive").and_then(|v| v.as_bool()),
        Some(false),
        "leaving 必须 alive=false：{m}"
    );
    // 未知节点 leave → false（幂等无操作）
    let miss = leave_member(&db, Uuid::now_v7())
        .await
        .unwrap_or_else(|e| panic!("leave 失败：{e}"));
    assert!(!miss, "未知节点 leave 必须返回 false");
}

#[test]
fn cluster_subcommand_parses() {
    use admin_cli::cluster_cmd::ClusterCli;
    use clap::Parser;
    let ClusterCli { command: cmd } = ClusterCli::parse_from(["cluster", "status"]);
    assert!(matches!(cmd, AdminClusterCmd::Status));
    let id = Uuid::now_v7();
    let ClusterCli { command: join } = ClusterCli::parse_from([
        "cluster",
        "join",
        "--member",
        &format!("{id}=http://10.0.0.3:8080"),
    ]);
    assert!(matches!(join, AdminClusterCmd::Join { .. }));
    let ClusterCli { command: leave } =
        ClusterCli::parse_from(["cluster", "leave", "--node", &id.to_string()]);
    assert!(matches!(leave, AdminClusterCmd::Leave { node } if node == id));
    let ClusterCli { command: init } = ClusterCli::parse_from([
        "cluster",
        "bootstrap",
        "--member",
        &format!("{id}=http://10.0.0.1:8080"),
    ]);
    assert!(matches!(init, AdminClusterCmd::Init { .. }));
}
