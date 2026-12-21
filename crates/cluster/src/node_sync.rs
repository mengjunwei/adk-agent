//! nodes 表心跳同步：把 gossip 视图周期性 upsert 进协调库 nodes 表（设计 §2.2 集群域）。
//! nodes 表是管理面/探针的持久视图；路由与接管判定仍以 gossip 实时视图 + 租约为准。
//!
//! 落库键 = 视图行携带的节点 UUID（头部身份映射，gossip KV `node/uuid` 上报）；
//! uuid 缺失的行（节点尚未上报）跳过不落库并告警，下轮同步自然补上。
//!
//! state 取值域对齐 main 迁移 CHECK between(1,4)：
//! 1 joining / 2 active / 3 leaving / 4 gone——gossip Alive 映射 active(2)，
//! Dead（失败探测或 leaving 标记）映射 gone(4)。
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio::sync::watch;
use util::{AppError, AppResult};

use crate::discovery::Discovery;
use crate::router::MembershipView;

/// nodes.state：active（gossip Alive 对应值）。
const STATE_ACTIVE: i16 = 2;
/// nodes.state：gone（gossip Dead 对应值）。
const STATE_GONE: i16 = 4;

pub struct NodeSync {
    view: Arc<dyn MembershipView>,
    db: Arc<db_core::Database>,
    interval: Duration,
}

impl NodeSync {
    /// 生产构造：视图源为 Discovery。
    pub fn new(discovery: Arc<Discovery>, db: Arc<db_core::Database>) -> Self {
        Self {
            view: discovery,
            db,
            interval: Duration::from_secs(5),
        }
    }

    /// 注入视图源的构造变体（测试与装配定制）。
    pub fn new_with_view(view: Arc<dyn MembershipView>, db: Arc<db_core::Database>) -> Self {
        Self {
            view,
            db,
            interval: Duration::from_secs(5),
        }
    }

    /// 同步间隔覆盖（HA H1-b 接管加速）：`[ha].node_sync_interval_secs` 换算注入
    /// ——gossip 视图到协调库 nodes 表的落库节奏可调密（缺省 5s 保守值不变）。
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// 当前同步间隔（测试断言/观测面）。
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// 单次同步：全部视图行 upsert（主键 = 视图携带的节点 UUID，头部身份映射）；
    /// 返回视图行数。uuid 缺失的行（未上报节点）跳过不落库并告警。
    pub async fn sync_once(&self) -> AppResult<usize> {
        let views = self.view.live_nodes().await;
        let conn = self.db.conn();
        let now = chrono::Utc::now();
        for v in &views {
            let Ok(node_uuid) = uuid::Uuid::parse_str(&v.uuid) else {
                tracing::warn!(node = %v.node_id, "gossip 视图行缺节点 UUID，跳过落库");
                continue;
            };
            let existing = db_entities::nodes::Entity::find()
                .filter(db_entities::nodes::Column::NodeId.eq(node_uuid))
                .one(conn)
                .await
                .map_err(|e| AppError::Database(format!("nodes 查询失败：{e}")))?;
            let state = if v.state == "Alive" {
                STATE_ACTIVE
            } else {
                STATE_GONE
            };
            match existing {
                Some(m) => {
                    let mut am: db_entities::nodes::ActiveModel = m.into();
                    am.addr = Set(v.addr.clone());
                    am.state = Set(state);
                    am.last_heartbeat_at = Set(now);
                    am.update(conn)
                        .await
                        .map_err(|e| AppError::Database(format!("nodes 更新失败：{e}")))?;
                }
                None => {
                    let am = db_entities::nodes::ActiveModel {
                        node_id: Set(node_uuid),
                        addr: Set(v.addr.clone()),
                        version: Set(env!("CARGO_PKG_VERSION").to_string()),
                        capabilities: Set(Some(serde_json::json!({}))),
                        state: Set(state),
                        last_heartbeat_at: Set(now),
                        joined_at: Set(now),
                    };
                    am.insert(conn)
                        .await
                        .map_err(|e| AppError::Database(format!("nodes 插入失败：{e}")))?;
                }
            }
        }
        Ok(views.len())
    }

    /// 周期同步循环（装配处 spawn；优雅关停经 watch 信号）。
    pub async fn spawn_loop(self, mut stop: watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                _ = stop.changed() => { return; }
                _ = ticker.tick() => {
                    if let Err(e) = self.sync_once().await {
                        tracing::warn!(error = %e, "nodes 表同步失败（下轮重试）");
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

    use crate::NodeView;

    /// 空视图（不产任何行——本测试只断言间隔装配位，不触同步行为）。
    struct NullView;

    #[async_trait::async_trait]
    impl crate::MembershipView for NullView {
        async fn live_nodes(&self) -> Vec<NodeView> {
            Vec::new()
        }
    }

    /// HA H1-b 配置生效断言：缺省 5s 不变（保守值语义），with_interval 覆盖落到
    /// 实例字段——spawn_loop 的 ticker 间隔即此值（跨节点行为面由 cluster_setup
    /// 装配与 [ha] 段端到端消费）。
    #[tokio::test]
    async fn with_interval_overrides_sync_interval() {
        let Some(db) = db_core::Database::test_sqlite().await.ok() else {
            return; // 环境夹具不可用静默跳过（惯例）
        };
        let default_ns = crate::NodeSync::new_with_view(Arc::new(NullView), Arc::new(db));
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
}
