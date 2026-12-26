//! 集群成员表运维（P5：直读/直写共享 DB `nodes` 表——raft/gossip 退役后成员表即
//! 集群事实源，设计蓝图 §5 P5）。节点启动即自注册（cluster::NodeSync 心跳 upsert
//! 本节点行），本模块是同一注册面的运维手工等价入口：
//! - `status`：成员表状态视图（直读 nodes 表；活性 = 心跳新鲜度计算，非写入态）；
//! - `init`/`bootstrap`：成员清单幂等 upsert（预播种/手工修复；与自注册一致语义）；
//! - `join`：单成员 upsert（预登记地址，节点进程未起也可见）；
//! - `leave`：成员置 `leaving`（退网标记；行保留审计，`join` 可重新拉回）。
//! P5 起 raft「leader」概念消失——status 输出为成员表视图（无 leader 字段），
//! 字段对齐 nodes 表列（node_id=节点 UUID/addr/state/last_heartbeat_at/joined_at）。
#![allow(clippy::print_stdout)] // CLI 用户面输出（计划 1 豁免条款只限 bin target；本模块因测试需从 lib 访问挂 lib，就地豁免）
use clap::{Parser, Subcommand};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 心跳失联阈值（秒）：status 视图活性计算口径——`last_heartbeat_at` 距今超过
/// 本值即视为失联（alive=false）。与节点侧自注册心跳的清理口径同源
///（cluster::NodeSync 以同一阈值把超时 active 行置 gone；默认心跳间隔 5s =
/// `[ha].node_sync_interval_secs`，30s ≈ 6 拍未更新）。
pub const HEARTBEAT_STALE_AFTER_SECS: i64 = 30;

/// `admin-cli cluster` 子树。
#[derive(Parser, Debug)]
pub struct ClusterCli {
    #[command(subcommand)]
    pub command: AdminClusterCmd,
}

#[derive(Subcommand, Debug)]
pub enum AdminClusterCmd {
    /// 查看集群成员表状态（直读共享 DB nodes 表；活性=心跳新鲜度计算）
    Status,
    /// 集群成员预注册（幂等可重入）：向共享注册面写入成员清单（与节点自注册
    /// 同语义，不再经过 raft 提案）。成员格式 `<节点UUID>=<addr>`（可多次）。
    #[command(alias = "bootstrap")]
    Init {
        /// 成员清单 节点UUID=addr（可多次；如 --member 0192…=http://10.0.0.1:8080）
        #[arg(long = "member")]
        members: Vec<String>,
    },
    /// 加入节点（单成员幂等 upsert；节点自身启动即自注册，本命令用于预登记地址）
    Join {
        /// 成员 节点UUID=addr（节点 UUID 见其数据目录 node-uuid 文件或 ADK_NODE_UUID）
        #[arg(long)]
        member: String,
    },
    /// 成员退网（置 state=leaving；节点随后停机即从活跃视图消失，行保留审计）
    Leave {
        /// 退网节点 UUID
        #[arg(long)]
        node: Uuid,
    },
}

impl AdminClusterCmd {
    pub async fn run(&self, db: &db_core::Database) -> AppResult<()> {
        match self {
            AdminClusterCmd::Status => {
                let view = members_view(db).await?;
                println!("{view}");
                Ok(())
            }
            AdminClusterCmd::Init { members } => {
                let specs = parse_member_specs(members)?;
                let n = upsert_members(db, &specs).await?;
                println!("集群成员注册完成：{n} 个成员已写入共享注册面（幂等 upsert）");
                Ok(())
            }
            AdminClusterCmd::Join { member } => {
                let specs = parse_member_specs(std::slice::from_ref(member))?;
                upsert_members(db, &specs).await?;
                println!("节点已加入共享注册面（幂等 upsert）");
                Ok(())
            }
            AdminClusterCmd::Leave { node } => {
                if leave_member(db, *node).await? {
                    println!("节点 {node} 已置 leaving（行保留审计；重新加入用 cluster join）");
                } else {
                    println!("节点 {node} 不在成员表中（无操作）");
                }
                Ok(())
            }
        }
    }
}

/// nodes.state 取值域（迁移 CHECK between(1,4)）：1 joining / 2 active / 3 leaving /
/// 4 gone。心跳 upsert 写 active；leave 写 leaving；超时 active 行由节点侧心跳
/// 同步置 gone（读取侧活性一律按新鲜度计算，state 列只是最后写入态）。
mod state {
    pub const JOINING: i16 = 1;
    pub const ACTIVE: i16 = 2;
    pub const LEAVING: i16 = 3;
    pub const GONE: i16 = 4;
}

/// state 数值 → 可读名（status 视图输出用；对齐迁移注释的语义命名）。
fn state_name(v: i16) -> &'static str {
    match v {
        state::JOINING => "joining",
        state::ACTIVE => "active",
        state::LEAVING => "leaving",
        state::GONE => "gone",
        _ => "gone",
    }
}

/// 成员表状态视图（status 命令数据面；直读 nodes 表全行）：
/// `{initialized, members:[{node_id, addr, state, alive, last_heartbeat_at,
/// joined_at, version}]}`。`initialized` = 存在 active/leaving 状态行（集群已组建
/// 过的口径）；`alive` = active 行且心跳未超 [`HEARTBEAT_STALE_AFTER_SECS`]。
/// 按节点 UUID 排序（稳定输出，便于脚本 diff）。
pub async fn members_view(db: &db_core::Database) -> AppResult<serde_json::Value> {
    let rows = db_entities::nodes::Entity::find()
        .all(db.conn())
        .await
        .map_err(crate::db_err)?;
    let now = chrono::Utc::now();
    let mut members: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            let age_secs = (now - r.last_heartbeat_at).num_seconds();
            let alive = r.state == state::ACTIVE && age_secs < HEARTBEAT_STALE_AFTER_SECS;
            serde_json::json!({
                "node_id": r.node_id.to_string(),
                "addr": r.addr,
                "state": state_name(r.state),
                "alive": alive,
                "heartbeat_age_secs": age_secs.max(0),
                "last_heartbeat_at": r.last_heartbeat_at.to_rfc3339(),
                "joined_at": r.joined_at.to_rfc3339(),
                "version": r.version,
            })
        })
        .collect();
    members.sort_by(|a, b| {
        a.get("node_id")
            .and_then(|v| v.as_str())
            .cmp(&b.get("node_id").and_then(|v| v.as_str()))
    });
    let initialized = rows
        .iter()
        .any(|r| r.state == state::ACTIVE || r.state == state::LEAVING);
    Ok(serde_json::json!({
        "initialized": initialized,
        "members": members,
    }))
}

/// 成员幂等 upsert（bootstrap/join 数据面）：按节点 UUID 查行——存在则更新
/// addr/state=active/心跳，不存在则插入（joined_at=now）。返回写入成员数。
/// 语义与节点自注册（cluster::NodeSync 心跳）完全一致。
pub async fn upsert_members(db: &db_core::Database, specs: &[(Uuid, String)]) -> AppResult<usize> {
    let now = chrono::Utc::now();
    for (node_id, addr) in specs {
        let existing = db_entities::nodes::Entity::find_by_id(*node_id)
            .one(db.conn())
            .await
            .map_err(crate::db_err)?;
        match existing {
            Some(m) => {
                let mut am: db_entities::nodes::ActiveModel = m.into();
                am.addr = Set(addr.clone());
                am.state = Set(state::ACTIVE);
                am.last_heartbeat_at = Set(now);
                am.update(db.conn()).await.map_err(crate::db_err)?;
            }
            None => {
                let am = db_entities::nodes::ActiveModel {
                    node_id: Set(*node_id),
                    addr: Set(addr.clone()),
                    version: Set(env!("CARGO_PKG_VERSION").to_string()),
                    capabilities: Set(Some(serde_json::json!({}))),
                    state: Set(state::ACTIVE),
                    last_heartbeat_at: Set(now),
                    joined_at: Set(now),
                };
                am.insert(db.conn()).await.map_err(crate::db_err)?;
            }
        }
    }
    Ok(specs.len())
}

/// 成员退网（leave 数据面）：置 state=leaving；节点不存在返回 false。
pub async fn leave_member(db: &db_core::Database, node_id: Uuid) -> AppResult<bool> {
    let existing = db_entities::nodes::Entity::find_by_id(node_id)
        .one(db.conn())
        .await
        .map_err(crate::db_err)?;
    let Some(m) = existing else {
        return Ok(false);
    };
    let mut am: db_entities::nodes::ActiveModel = m.into();
    am.state = Set(state::LEAVING);
    am.update(db.conn()).await.map_err(crate::db_err)?;
    Ok(true)
}

/// `--member <UUID>=<addr>` 清单解析（init/join 子命令）：非空、合法 UUID、addr
/// 非空、无重复。P5 起成员身份是节点 UUID（nodes 表主键；raft u64 节点号已随
/// consensus 退役）——旧脚本以数字节点号传入会在解析期快败并给出迁移指引。
fn parse_member_specs(specs: &[String]) -> AppResult<Vec<(Uuid, String)>> {
    if specs.is_empty() {
        return Err(AppError::Invalid(
            "至少需要一个成员：--member <节点UUID>=<addr>（可多次；节点 UUID 见其数据目录 \
             node-uuid 文件）"
                .into(),
        ));
    }
    let mut records = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for spec in specs {
        let (id, addr) = spec.split_once('=').ok_or_else(|| {
            AppError::Invalid(format!("--member「{spec}」非法（格式：节点UUID=addr）"))
        })?;
        let node_id: Uuid = id.trim().parse().map_err(|_| {
            AppError::Invalid(format!(
                "--member 节点身份「{id}」非法（须为 UUID；P5 起成员身份是节点 UUID，\
                 raft 数字节点号已退役——UUID 见节点数据目录 node-uuid 文件）"
            ))
        })?;
        let addr = addr.trim();
        if addr.is_empty() {
            return Err(AppError::Invalid(format!(
                "--member 节点 {node_id} 的 addr 为空（格式：节点UUID=addr）"
            )));
        }
        if !seen.insert(node_id) {
            return Err(AppError::Invalid(format!("--member 重复节点 {node_id}")));
        }
        records.push((node_id, addr.to_string()));
    }
    Ok(records)
}

// ---------------------------------------------------------------------------
// 测试：--member 清单解析（快败面；纯同步零网络）+ 数据面（临时库直验）
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::parse_member_specs;

    #[test]
    fn parse_member_specs_accepts_multi_members() {
        let a = uuid::Uuid::now_v7();
        let b = uuid::Uuid::now_v7();
        let records = parse_member_specs(&[
            format!("{a}=http://127.0.0.1:8080"),
            format!("{b}=http://127.0.0.2:8080"),
        ])
        .unwrap_or_else(|e| panic!("合法清单必须可解析：{e}"));
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].0, a);
        assert_eq!(records[1].1, "http://127.0.0.2:8080");
    }

    #[test]
    fn parse_member_specs_requires_at_least_one() {
        let err = parse_member_specs(&[])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("--member"), "空清单必须给出用法指引：{err}");
    }

    #[test]
    fn parse_member_specs_rejects_malformed_and_duplicates() {
        let err = parse_member_specs(&["1http://a".into()])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("非法"), "缺 = 必须拒绝：{err}");
        let a = uuid::Uuid::now_v7();
        let err = parse_member_specs(&[format!("{a}=http://a"), format!("{a}=http://b")])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("重复节点"), "重复节点必须拒绝：{err}");
        // raft 时代的数字节点号必须快败并给出迁移指引（P5 成员身份=UUID）
        let err = parse_member_specs(&["1=http://a:8080".into()])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("UUID"),
            "数字节点号必须拒绝并指明 UUID 迁移口径：{err}"
        );
    }
}
