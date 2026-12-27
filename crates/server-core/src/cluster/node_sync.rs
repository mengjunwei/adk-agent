//! 节点自注册心跳：周期 upsert 本节点行进共享 DB `nodes` 表（P5 起成员/活性事实源，
//! 设计蓝图 §5 P5——raft/gossip 退役后节点互达不再有发现层：健康与寻址走共享 DB
//! + 直连地址）。
//!
//! 落库键 = 本节点 UUID（ADK_NODE_UUID 或数据目录持久文件，cluster_setup 解析）；
//! addr = ADK_ADVERTISE_ADDR（未配置以 [server] listen 兜底）。除自注册外，本循环
//! 兼做失联清理：把心跳超时（[`HEARTBEAT_STALE_AFTER_SECS`]）的 active 行置
//! gone(4)。state 列只是最后写入态——读取侧活性一律按心跳新鲜度计算
//!（admin-cli `cluster status` 同口径）。
//!
//! state 取值域对齐 main 迁移 CHECK between(1,4)：
//! 1 joining / 2 active / 3 leaving / 4 gone——自注册写 active(2)，失联清理写
//! gone(4)；join/leave 的显式写面在 admin-cli（leaving 行不被本循环触碰）。
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio::sync::watch;
use util::{AppError, AppResult};
use uuid::Uuid;

/// DbErr → AppError 统一映射（域 crate 同款惯例；db-core 不提供 map_db_err）。
fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 心跳失联阈值（秒）：超过本值未续心跳的 active 行视为失联，由本循环置 gone(4)。
/// 与 admin-cli `cluster status` 的活性计算口径同源（默认心跳间隔 5s =
/// `[ha].node_sync_interval_secs`，30s ≈ 6 拍未更新）。
pub const HEARTBEAT_STALE_AFTER_SECS: i64 = 30;

/// nodes.state：active（自注册心跳写入值）。
const STATE_ACTIVE: i16 = 2;
/// nodes.state：gone（失联清理写入值）。
const STATE_GONE: i16 = 4;

pub struct NodeSync {
    db: Arc<db_core::Database>,
    self_node_uuid: Uuid,
    self_addr: String,
    interval: Duration,
}

impl NodeSync {
    /// 生产构造：自注册身份 = 节点 UUID + 业务 http 地址（ADK_ADVERTISE_ADDR 口径）。
    pub fn new(db: Arc<db_core::Database>, self_node_uuid: Uuid, self_addr: String) -> Self {
        Self {
            db,
            self_node_uuid,
            self_addr,
            interval: Duration::from_secs(5),
        }
    }

    /// 同步间隔覆盖（HA H1-b 接管加速）：`[ha].node_sync_interval_secs` 换算注入
    /// ——自注册心跳与失联清理的节奏可调密（缺省 5s 保守值不变）。
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// 当前同步间隔（测试断言/观测面）。
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// 单次同步：① 本节点行 upsert（state=active、addr/心跳刷新——重启换 addr
    /// 不换身份）；② 失联清理：心跳超阈值的 active 行置 gone（幂等，任意节点均可
    /// 执行——共享 DB 单事实源，无协调需要）。
    pub async fn sync_once(&self) -> AppResult<()> {
        use sea_orm::TransactionTrait;
        let conn = self.db.conn();
        let now = chrono::Utc::now();
        let txn = conn.begin().await.map_err(db_err)?;
        let existing = db_entities::nodes::Entity::find_by_id(self.self_node_uuid)
            .one(&txn)
            .await
            .map_err(db_err)?;
        match existing {
            Some(m) => {
                let mut am: db_entities::nodes::ActiveModel = m.into();
                am.addr = Set(self.self_addr.clone());
                am.state = Set(STATE_ACTIVE);
                am.last_heartbeat_at = Set(now);
                am.update(&txn).await.map_err(db_err)?;
            }
            None => {
                let am = db_entities::nodes::ActiveModel {
                    node_id: Set(self.self_node_uuid),
                    addr: Set(self.self_addr.clone()),
                    version: Set(env!("CARGO_PKG_VERSION").to_string()),
                    capabilities: Set(Some(serde_json::json!({}))),
                    state: Set(STATE_ACTIVE),
                    last_heartbeat_at: Set(now),
                    joined_at: Set(now),
                };
                am.insert(&txn).await.map_err(db_err)?;
            }
        }
        // 失联清理：只动 active 行（joining/leaving/gone 是显式/终态写面，不回写）
        let cutoff = now - chrono::Duration::seconds(HEARTBEAT_STALE_AFTER_SECS);
        db_entities::nodes::Entity::update_many()
            .col_expr(
                db_entities::nodes::Column::State,
                sea_orm::sea_query::Expr::value(STATE_GONE),
            )
            .filter(db_entities::nodes::Column::State.eq(STATE_ACTIVE))
            .filter(db_entities::nodes::Column::LastHeartbeatAt.lt(cutoff))
            .exec(&txn)
            .await
            .map_err(db_err)?;
        txn.commit().await.map_err(db_err)?;
        Ok(())
    }

    /// 周期心跳循环（装配处 spawn；优雅关停经 watch 信号）。
    pub async fn spawn_loop(self, mut stop: watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                _ = stop.changed() => { return; }
                _ = ticker.tick() => {
                    if let Err(e) = self.sync_once().await {
                        tracing::warn!(error = %e, "nodes 表自注册心跳失败（下轮重试）");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    async fn test_db() -> db_core::Database {
        let db = db_core::Database::test_sqlite()
            .await
            .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("迁移失败：{e:?}"));
        db
    }

    /// HA H1-b 配置生效断言：缺省 5s 不变（保守值语义），with_interval 覆盖落到
    /// 实例字段——spawn_loop 的 ticker 间隔即此值（跨节点行为面由 cluster_setup
    /// 装配与 [ha] 段端到端消费）。
    #[tokio::test]
    async fn with_interval_overrides_sync_interval() {
        let Some(db) = db_core::Database::test_sqlite().await.ok() else {
            return; // 环境夹具不可用静默跳过（惯例）
        };
        let default_ns =
            super::NodeSync::new(Arc::new(db), uuid::Uuid::now_v7(), "http://a".into());
        assert_eq!(
            default_ns.interval(),
            Duration::from_secs(5),
            "缺省同步间隔 5s（历史行为）"
        );
        let tuned = default_ns.with_interval(Duration::from_secs(1));
        assert_eq!(
            tuned.interval(),
            Duration::from_secs(1),
            "with_interval 覆盖必须生效（[ha].node_sync_interval_secs 注入位）"
        );
    }

    /// 自注册：首次 sync_once 插入本节点行（active + addr + 心跳），再次 sync_once
    /// 更新同一行（换 addr 不换身份，幂等不新增）。
    #[tokio::test]
    async fn sync_once_registers_self_idempotently() {
        let db = test_db().await;
        let me = uuid::Uuid::now_v7();
        let ns = super::NodeSync::new(Arc::new(db.clone()), me, "http://10.0.0.1:8080".into());
        ns.sync_once()
            .await
            .unwrap_or_else(|e| panic!("首注册失败：{e}"));
        ns.sync_once()
            .await
            .unwrap_or_else(|e| panic!("复注册失败：{e}"));
        let rows = db_entities::nodes::Entity::find()
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查询失败：{e}"));
        assert_eq!(rows.len(), 1, "自注册必须幂等（单行）：{rows:?}");
        assert_eq!(rows[0].node_id, me);
        assert_eq!(rows[0].addr, "http://10.0.0.1:8080");
        assert_eq!(rows[0].state, 2, "自注册写 active");
    }

    /// 失联清理：超阈值的他人 active 行被置 gone(4)；fresh active 行与 leaving 行
    /// 不被触碰；本节点行恒 active。
    #[tokio::test]
    async fn sync_once_sweeps_stale_peers_to_gone() {
        let db = test_db().await;
        let me = uuid::Uuid::now_v7();
        let stale_peer = uuid::Uuid::now_v7();
        let fresh_peer = uuid::Uuid::now_v7();
        let leaving_peer = uuid::Uuid::now_v7();
        let now = chrono::Utc::now();
        let stale_cut = now - chrono::Duration::seconds(super::HEARTBEAT_STALE_AFTER_SECS + 60);
        for (id, addr, state, hb) in [
            (stale_peer, "http://10.0.0.9:8080", 2i16, stale_cut),
            (fresh_peer, "http://10.0.0.2:8080", 2, now),
            (leaving_peer, "http://10.0.0.3:8080", 3, stale_cut),
        ] {
            let am = db_entities::nodes::ActiveModel {
                node_id: Set(id),
                addr: Set(addr.into()),
                version: Set("0.1.0".into()),
                capabilities: Set(Some(serde_json::json!({}))),
                state: Set(state),
                last_heartbeat_at: Set(hb),
                joined_at: Set(now),
            };
            am.insert(db.conn())
                .await
                .unwrap_or_else(|e| panic!("种子行插入失败：{e}"));
        }
        let ns = super::NodeSync::new(Arc::new(db.clone()), me, "http://10.0.0.1:8080".into());
        ns.sync_once()
            .await
            .unwrap_or_else(|e| panic!("同步失败：{e}"));
        let state_of = |rows: &[(uuid::Uuid, i16)], id: &uuid::Uuid| {
            rows.iter()
                .find(|(k, _)| k == id)
                .map(|(_, s)| *s)
                .unwrap_or_else(|| panic!("节点 {id} 行缺失"))
        };
        let rows = db_entities::nodes::Entity::find()
            .all(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查询失败：{e}"))
            .into_iter()
            .map(|m| (m.node_id, m.state))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 4, "四行俱全（自注册 + 三种子）：{rows:?}");
        assert_eq!(state_of(&rows, &me), 2, "本节点行恒 active");
        assert_eq!(
            state_of(&rows, &stale_peer),
            4,
            "超阈值 active 行必须被置 gone"
        );
        assert_eq!(state_of(&rows, &fresh_peer), 2, "fresh active 行不被触碰");
        assert_eq!(
            state_of(&rows, &leaving_peer),
            3,
            "leaving 行不被失联清理触碰"
        );
    }
}
