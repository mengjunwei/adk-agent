//! consensus 存储层测试（RaftLogStore + RaftStateMachineStore 落节点本地 SQLite）。
//! 离线运行：rusqlite 临时文件库，无网络依赖。
use std::collections::BTreeSet;
use std::path::PathBuf;

use futures::stream;
use openraft::storage::{
    IOFlushed, RaftLogReader, RaftLogStorage, RaftSnapshotBuilder, RaftStateMachine,
};
use openraft::type_config::alias::{CommittedLeaderIdOf, EntryOf, LogIdOf};
use openraft::vote::RaftLeaderId;
use openraft::{BasicNode, EntryPayload, LogId, Membership, Vote};

use consensus::store::{RaftDb, RaftLogStore, RaftStateMachineStore};
use consensus::types::{ClientRequest, NodeRecord, TypeConfig};

/// 测试专用断言：存储层 IO 失败必须显式 panic（禁 unwrap/expect 下的强断言写法）。
fn expect_io<T>(label: &str, r: Result<T, std::io::Error>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{label} 失败：{e}"),
    }
}

/// 测试专用断言：AppResult 失败显式 panic。
fn expect_app<T>(label: &str, r: util::AppResult<T>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{label} 失败：{e}"),
    }
}

fn tmp_db(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("adk-raft-test-{name}-{}.db", util_id::new_id()));
    p
}

/// openraft 0.10：LogId 的 leader 部分是 CommittedLeaderId（默认 adv LeaderId<u64, u64>，
/// 构造走 RaftLeaderId::new trait 方法）。
fn log_id(term: u64, index: u64) -> LogIdOf<TypeConfig> {
    LogId::new(CommittedLeaderIdOf::<TypeConfig>::new(term, 1), index)
}

fn blank_entry(term: u64, index: u64) -> EntryOf<TypeConfig> {
    EntryOf::<TypeConfig> {
        log_id: log_id(term, index),
        payload: EntryPayload::Blank,
    }
}

fn set_members_entry(term: u64, index: u64, addrs: &[(u64, &str)]) -> EntryOf<TypeConfig> {
    let members: Vec<NodeRecord> = addrs
        .iter()
        .map(|(id, addr)| NodeRecord {
            node_id: *id,
            addr: (*addr).into(),
        })
        .collect();
    EntryOf::<TypeConfig> {
        log_id: log_id(term, index),
        payload: EntryPayload::Normal(ClientRequest::SetMembers { members }),
    }
}

fn open_db(name: &str) -> RaftDb {
    match RaftDb::open(&tmp_db(name)) {
        Ok(db) => db,
        Err(e) => panic!("RaftDb::open({name}) 失败：{e}"),
    }
}

#[tokio::test]
async fn vote_roundtrip() {
    let db = open_db("vote");
    let mut store = RaftLogStore::new(&db);
    let vote = Vote::new(3, 7);
    expect_io("save_vote", store.save_vote(&vote).await);
    let got = expect_io("read_vote", store.read_vote().await);
    assert_eq!(got, Some(vote));
}

#[tokio::test]
async fn append_and_log_state() {
    let db = open_db("log");
    let mut store = RaftLogStore::new(&db);
    let state0 = expect_io("get_log_state", store.get_log_state().await);
    assert!(state0.last_log_id.is_none(), "空库 last_log_id 为 None");
    // 两条日志：Blank + Normal(SetMembers)；IOFlushed 以 noop 回调直打 trait append
    let entries = vec![
        blank_entry(1, 1),
        set_members_entry(1, 2, &[(1, "http://10.0.0.1:8080")]),
    ];
    expect_io(
        "append",
        store.append(entries, IOFlushed::<TypeConfig>::noop()).await,
    );
    let state1 = expect_io("get_log_state", store.get_log_state().await);
    assert_eq!(state1.last_log_id, Some(log_id(1, 2)));
    // reader 读回
    let mut reader = store.get_log_reader().await;
    let back = expect_io(
        "try_get_log_entries",
        reader.try_get_log_entries(1..3).await,
    );
    assert_eq!(back.len(), 2);
    assert_eq!(back[1].log_id, log_id(1, 2));
}

#[tokio::test]
async fn truncate_and_purge_keep_log_contiguous() {
    let db = open_db("trunc");
    let mut store = RaftLogStore::new(&db);
    let entries: Vec<EntryOf<TypeConfig>> = (1..=4).map(|i| blank_entry(1, i)).collect();
    expect_io(
        "append",
        store.append(entries, IOFlushed::<TypeConfig>::noop()).await,
    );
    // 截断 last_log_id=(1,2) 之后的日志（[3, +∞)，排他语义）：follower 冲突日志删除
    expect_io(
        "truncate_after",
        store.truncate_after(Some(log_id(1, 2))).await,
    );
    let state = expect_io("get_log_state", store.get_log_state().await);
    assert_eq!(state.last_log_id, Some(log_id(1, 2)));
    // 清理 [0, 2]（含端点）：已应用日志压缩
    expect_io("purge", store.purge(log_id(1, 2)).await);
    let state2 = expect_io("get_log_state", store.get_log_state().await);
    assert_eq!(
        state2.last_purged_log_id,
        Some(log_id(1, 2)),
        "purge 后记录 last_purged"
    );
    // openraft LogState 语义：无条目时 last_log_id 回落为 last_purged_log_id
    assert_eq!(
        state2.last_log_id,
        Some(log_id(1, 2)),
        "日志清空后 last_log_id 回落 last_purged"
    );
    let mut reader = store.get_log_reader().await;
    let left = expect_io(
        "try_get_log_entries",
        reader.try_get_log_entries(0..10).await,
    );
    assert!(left.is_empty(), "purge 后区间内无可读日志");
}

#[tokio::test]
async fn apply_updates_cluster_meta_and_membership() {
    let db = open_db("sm");
    let mut sm = RaftStateMachineStore::new(&db);
    let voters = BTreeSet::from([1u64]);
    // 0.10：Membership::new 返回 Result 且 voter 必须有 node——测试用 new_with_defaults
    let members = Membership::<u64, BasicNode>::new_with_defaults(vec![voters], []);
    let entries = vec![
        EntryOf::<TypeConfig> {
            log_id: log_id(1, 1),
            payload: EntryPayload::Membership(members.clone()),
        },
        set_members_entry(
            1,
            2,
            &[(1, "http://10.0.0.1:8080"), (2, "http://10.0.0.2:8080")],
        ),
    ];
    // apply 接收 Stream<Item = Result<EntryResponder>>；外部测试无 responder（None）
    let strm = stream::iter(entries.into_iter().map(|e| Ok((e, None))));
    expect_io("apply", sm.apply(strm).await);
    // applied_state 反映 last_applied 与 membership
    let (applied, membership) = expect_io("applied_state", sm.applied_state().await);
    assert_eq!(applied, Some(log_id(1, 2)));
    assert_eq!(membership.membership(), &members);
    // 外部只读快照：ClusterMeta 已更新
    let meta = expect_app("read_meta", sm.read_meta().await);
    assert_eq!(meta.members.len(), 2);
    assert_eq!(meta.members[1].addr, "http://10.0.0.2:8080");
}

#[tokio::test]
async fn snapshot_build_and_install_roundtrip() {
    let db = open_db("snap");
    let mut sm = RaftStateMachineStore::new(&db);
    let entries = vec![set_members_entry(1, 1, &[(1, "http://10.0.0.1:8080")])];
    let strm = stream::iter(entries.into_iter().map(|e| Ok((e, None))));
    expect_io("apply", sm.apply(strm).await);
    // 构建快照
    let mut builder = sm.get_snapshot_builder().await;
    let snap = expect_io("build_snapshot", builder.build_snapshot().await);
    assert_eq!(snap.meta.last_log_id, Some(log_id(1, 1)));
    // 装到全新状态机（模拟 follower 收快照；0.10 快照载荷无 Box 包裹）
    let db2 = open_db("snap2");
    let mut sm2 = RaftStateMachineStore::new(&db2);
    expect_io(
        "install_snapshot",
        sm2.install_snapshot(&snap.meta, snap.snapshot).await,
    );
    let meta2 = expect_app("read_meta", sm2.read_meta().await);
    assert_eq!(meta2.members.len(), 1, "快照恢复后 ClusterMeta 完整");
    let cur = expect_io("get_current_snapshot", sm2.get_current_snapshot().await);
    assert!(cur.is_some(), "安装后 get_current_snapshot 必须可见");
}

#[tokio::test]
async fn reopen_recovers_vote_logs_and_state_machine() {
    // 崩溃恢复核心面：同一文件关闭后重新 RaftDb::open，vote/log/state machine 全部恢复
    let path = tmp_db("reopen");

    // 第一进程：写 vote、append 两条日志、apply 一条
    {
        let db = match RaftDb::open(&path) {
            Ok(d) => d,
            Err(e) => panic!("open-1 失败：{e}"),
        };
        let mut log_store = RaftLogStore::new(&db);
        let vote = Vote::new_committed(3, 1);
        expect_io("save_vote", log_store.save_vote(&vote).await);
        let entries: Vec<EntryOf<TypeConfig>> = vec![
            set_members_entry(1, 1, &[(1, "http://10.0.0.1:8080")]),
            set_members_entry(
                1,
                2,
                &[(1, "http://10.0.0.1:8080"), (2, "http://10.0.0.2:8080")],
            ),
        ];
        expect_io(
            "append",
            log_store
                .append(entries, IOFlushed::<TypeConfig>::noop())
                .await,
        );
        let mut sm = RaftStateMachineStore::new(&db);
        let apply_entries = vec![set_members_entry(1, 1, &[(1, "http://10.0.0.1:8080")])];
        let strm = stream::iter(apply_entries.into_iter().map(|e| Ok((e, None))));
        expect_io("apply", sm.apply(strm).await);
    } // 全部句柄 drop —— 模拟进程退出

    // 第二进程：重新 open，断言全部状态恢复
    let db = match RaftDb::open(&path) {
        Ok(d) => d,
        Err(e) => panic!("open-2 失败：{e}"),
    };
    let mut log_store = RaftLogStore::new(&db);
    let got_vote = expect_io("read_vote", log_store.read_vote().await);
    assert_eq!(got_vote, Some(Vote::new_committed(3, 1)), "vote 恢复");

    let log_state = expect_io("get_log_state", log_store.get_log_state().await);
    assert_eq!(
        log_state.last_log_id.map(|l| l.index),
        Some(2),
        "日志恢复到第二条"
    );

    let sm = RaftStateMachineStore::new(&db);
    let meta = expect_app("read_meta", sm.read_meta().await);
    assert_eq!(
        meta.members.len(),
        1,
        "membership 恢复（cluster_meta 持久化）"
    );
}
