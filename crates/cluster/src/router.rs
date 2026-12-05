//! 会话路由与接管（设计 §3.1）：sticky by session + 租约 + 宕机接管补写 run_interrupted。
//! 路由事实在共享 DB 的 session_assignments 表（写入方持会话租约）；互斥仲裁经 lease
//! （fencing generation）；事件经 transcript 落库（§4.1 映射：run_interrupted 落库 kind）。
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::discovery::NodeView;

/// 成员存活视图（发现层抽象：生产是 Discovery，测试用假视图）。
#[async_trait]
pub trait MembershipView: Send + Sync {
    /// 当前存活节点（state == "Alive"）。
    async fn live_nodes(&self) -> Vec<NodeView>;
}

#[async_trait]
impl MembershipView for crate::Discovery {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.members()
            .await
            .into_iter()
            .filter(|v| v.state == "Alive")
            .collect()
    }
}

/// 接管结果：是否补写了 run_interrupted、新的 assignment 节点（节点 UUID + 业务地址）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakeoverReport {
    pub interrupted: bool,
    pub new_node: Uuid,
    pub new_addr: String,
}

pub struct SessionRouter {
    db: Arc<db_core::Database>,
    view: Arc<dyn MembershipView>,
    lease: Arc<lease::LeaseStore>,
    transcript: Arc<transcript::TranscriptStore>,
    self_node_addr: String,
    self_node_uuid: Uuid,
    ttl: Duration,
}

impl SessionRouter {
    /// 生产构造（租约 TTL 默认 30s：接管检测窗口 = TTL + 心跳间隔）。
    /// self 节点以 (addr, uuid) 二元组标识——uuid 是协调库行与租约 owner 的键（头部身份映射）。
    pub fn new(
        db: Arc<db_core::Database>,
        view: Arc<dyn MembershipView>,
        lease: Arc<lease::LeaseStore>,
        transcript: Arc<transcript::TranscriptStore>,
        self_node_addr: impl Into<String>,
        self_node_uuid: Uuid,
    ) -> Self {
        Self {
            db,
            view,
            lease,
            transcript,
            self_node_addr: self_node_addr.into(),
            self_node_uuid,
            ttl: Duration::from_secs(30),
        }
    }

    fn lease_key(session_id: Uuid) -> String {
        format!("session:{session_id}")
    }

    async fn row(
        &self,
        session_id: Uuid,
    ) -> AppResult<Option<db_entities::session_assignments::Model>> {
        db_entities::session_assignments::Entity::find()
            .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
            .one(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("session_assignments 查询失败：{e}")))
    }

    /// sticky 路由：未过期且节点存活 → 原节点；否则选负载最低节点并写新 assignment。
    pub async fn assign(&self, session_id: Uuid) -> AppResult<Uuid> {
        let now = chrono::Utc::now();
        if let Some(m) = self.row(session_id).await? {
            let alive = self.alive_set().await?;
            if m.lease_expires_at > now && alive.contains(&m.node_id) {
                return Ok(m.node_id); // sticky：未过期 assignment 直接返回（节点 UUID）
            }
        }
        let nodes = self.view.live_nodes().await;
        // 只选携带节点 UUID 的存活行（uuid 是落库与租约 owner 的键；缺 uuid 的行不可路由）
        let target = nodes
            .iter()
            .filter(|v| Uuid::parse_str(&v.uuid).is_ok())
            .min_by_key(|v| {
                let load: u64 = v
                    .load
                    .get("sessions")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                (load, v.uuid.clone())
            })
            .map(|v| Uuid::parse_str(&v.uuid).unwrap_or_default());
        let Some(target) = target else {
            return Err(AppError::Database(
                "无携带节点 UUID 的存活节点可路由".into(),
            ));
        };
        self.write_assignment(session_id, target).await?;
        // 租约为兜底仲裁（assignment 行为主事实；owner 是目标节点 UUID 字符串）
        let _ = self
            .lease
            .acquire(&Self::lease_key(session_id), &target.to_string(), self.ttl)
            .await;
        Ok(target)
    }

    /// 当前 assignment 节点（不创建）。
    pub async fn node_of(&self, session_id: Uuid) -> AppResult<Option<Uuid>> {
        Ok(self.row(session_id).await?.map(|m| m.node_id))
    }

    /// 执行节点周期续租（心跳回路调用）：续 assignment 行的 lease_expires_at。
    /// 注：lease 表租约的 guard 续约（LeaseStore::renew 需持有 LeaseGuard）归执行路径
    /// （agent 运行时装配；agent::StoreSessionLease，key 同为 session:{session_id}、
    /// owner 亦为节点 UUID——口径一致）。本路由以 assignment 行为主事实，租约为接管仲裁
    /// 兜底（接管方经 acquire 抢占过期租约，fencing generation 单调保安全，设计 §3.1）；
    /// 会话租约语义边界见计划 Task 8 头部"D9 双租约划界"声明。
    pub async fn heartbeat(&self, session_id: Uuid) -> AppResult<()> {
        let Some(m) = self.row(session_id).await? else {
            return Ok(());
        };
        if m.node_id != self.self_node_uuid {
            return Ok(()); // 只续自己的
        }
        let mut am: db_entities::session_assignments::ActiveModel = m.into();
        am.lease_expires_at =
            Set(chrono::Utc::now() + chrono::Duration::from_std(self.ttl).unwrap_or_default());
        am.update(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("续租失败：{e}")))?;
        Ok(())
    }

    /// 宕机接管（任一节点可调）：assignment 过期或节点失联 →
    /// 判定"进行中 run"（尾部 RunStarted 无终态）→ 补写 run_interrupted → 重新 assign 到本节点。
    pub async fn takeover(&self, session_id: Uuid) -> AppResult<Option<TakeoverReport>> {
        let now = chrono::Utc::now();
        let Some(m) = self.row(session_id).await? else {
            return Ok(None);
        };
        let alive = self.alive_set().await?;
        let expired = m.lease_expires_at <= now;
        let gone = !alive.contains(&m.node_id);
        if !expired && !gone {
            return Ok(None); // 健康：无需接管
        }
        // §4.1 映射：非优雅宕机由接管方取得租约后补写 run_interrupted
        let interrupted = self.run_in_progress(session_id).await?;
        if interrupted {
            let meta = serde_json::json!({
                "reason": "node_failure",
                "previous_node": m.node_id.to_string(),
                "generation": m.generation,
                "taken_over_by": self.self_node_uuid.to_string(),
            });
            let mut batch = vec![transcript::NewSessionEvent {
                kind: transcript::EventKind::RUN_INTERRUPTED,
                role: None,
                agent_path: String::new(),
                text: None,
                content_ref: None,
                content_digest: None,
                meta: Some(meta),
                input_tokens: None,
                output_tokens: None,
            }];
            self.transcript.append(session_id, &mut batch).await?;
        }
        // 重新 assign 到接管节点（本节点）+ 接管租约
        self.write_assignment(session_id, self.self_node_uuid)
            .await?;
        let _ = self
            .lease
            .acquire(
                &Self::lease_key(session_id),
                &self.self_node_uuid.to_string(),
                self.ttl,
            )
            .await;
        Ok(Some(TakeoverReport {
            interrupted,
            new_node: self.self_node_uuid,
            new_addr: self.self_node_addr.clone(),
        }))
    }

    /// 307 重定向目标：节点业务地址（节点 UUID → live 视图 → nodes 表兜底）。
    pub async fn live_addr(&self, node_uuid: Uuid) -> Option<String> {
        let nodes = self.view.live_nodes().await;
        if let Some(v) = nodes.iter().find(|v| {
            Uuid::parse_str(&v.uuid).is_ok()
                && Uuid::parse_str(&v.uuid).unwrap_or_default() == node_uuid
        }) {
            return Some(v.addr.clone());
        }
        db_entities::nodes::Entity::find()
            .filter(db_entities::nodes::Column::NodeId.eq(node_uuid))
            .one(self.db.conn())
            .await
            .ok()
            .flatten()
            .map(|m| m.addr)
    }

    async fn alive_set(&self) -> AppResult<std::collections::HashSet<Uuid>> {
        let nodes = self.view.live_nodes().await;
        Ok(nodes
            .into_iter()
            .filter_map(|v| Uuid::parse_str(&v.uuid).ok())
            .collect())
    }

    /// 尾部事件倒序找 run 状态：RUN_STARTED 后无终态（FINISHED/ERROR/INTERRUPTED）即进行中。
    /// 只读路径直接 SeaORM 查 session_events 尾部（写入唯一出口仍是 TranscriptStore::append）。
    async fn run_in_progress(&self, session_id: Uuid) -> AppResult<bool> {
        use sea_orm::QueryOrder;
        let tail: Vec<i16> = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(session_id))
            .order_by_desc(db_entities::session_events::Column::Ordinal)
            .limit(64)
            .all(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("session_events 尾部查询失败：{e}")))?
            .into_iter()
            .map(|m| m.kind)
            .collect();
        for kind in tail {
            match kind {
                transcript::EventKind::RUN_FINISHED
                | transcript::EventKind::RUN_ERROR
                | transcript::EventKind::RUN_INTERRUPTED => return Ok(false),
                transcript::EventKind::RUN_STARTED => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    /// upsert assignment（generation 单调递增——接管 fencing 的事实源；节点键为节点 UUID）。
    async fn write_assignment(&self, session_id: Uuid, node_id: Uuid) -> AppResult<()> {
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::from_std(self.ttl).unwrap_or_default();
        let existing = self.row(session_id).await?;
        let am = db_entities::session_assignments::ActiveModel {
            session_id: Set(session_id),
            node_id: Set(node_id),
            lease_expires_at: Set(expires),
            generation: Set(existing.as_ref().map(|m| m.generation + 1).unwrap_or(1)),
        };
        if existing.is_some() {
            am.update(self.db.conn())
                .await
                .map_err(|e| AppError::Database(format!("assignment 更新失败：{e}")))?;
        } else {
            am.insert(self.db.conn())
                .await
                .map_err(|e| AppError::Database(format!("assignment 插入失败：{e}")))?;
        }
        Ok(())
    }
}
