//! 会话路由与接管（设计 §3.1）：sticky by session + 租约 + 宕机接管补写 run_interrupted。
//! 路由事实在共享 DB 的 session_assignments 表（行 CAS 仲裁）；互斥仲裁经 lease
//! （fencing generation，guard 域只服务 run 执行互斥与 takeover 门①——assign 不落
//! guard，M1 修复划界见 assign 注释）；事件经 transcript 落库（§4.1 映射：run_interrupted 落库 kind）。
use std::sync::Arc;
use std::time::Duration;

use agent::{SessionLease, StoreSessionLease};
use async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, ExprTrait, QueryFilter, QuerySelect, Set,
};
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
    /// 会话租约出口（agent 桥接实例，装配层与 run 侧装饰器共用同一实例——防重入
    /// 门闩对路由面与执行面同时生效）。直调框架 store 会绕过防重入守卫：框架
    /// acquire 对同 owner 未过期重入会重授予（epoch+1、TTL 重置），assign 指回本
    /// 节点会把活 run 的 600s 租约顶成 30s、同节点 takeover 尾部 release 会挂断活
    /// run 租约形成双主窗口（评审 I-2）。
    lease: StoreSessionLease,
    transcript: Arc<transcript::TranscriptStore>,
    self_node_addr: String,
    self_node_uuid: Uuid,
    ttl: Duration,
}

impl SessionRouter {
    /// 生产构造（租约 TTL 默认 30s：接管检测窗口 = TTL + 心跳间隔）。
    /// self 节点以 (addr, uuid) 二元组标识——uuid 是协调库行与租约 owner 的键（头部身份映射）。
    /// `lease` 必须传入与 run 侧装饰器（NodeScopedSessionLease）共用的同一桥接实例
    /// （cluster_setup 装配单实例），不得另行 new——防重入门闩是实例字段（评审 M-1）。
    pub fn new(
        db: Arc<db_core::Database>,
        view: Arc<dyn MembershipView>,
        lease: StoreSessionLease,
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

    /// assignment/租约 TTL 覆盖（HA H1-b 接管加速）：`[ha].assignment_ttl_secs`
    /// 换算注入——集群部署可调快（缺省 30s 保守值不变）。接管检测窗口 =
    /// TTL + 检测周期；fencing epoch 保证任意激进缩短后旧主苏醒也写不进状态。
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// 当前 TTL（测试断言/观测面）。
    pub fn ttl(&self) -> Duration {
        self.ttl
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
    ///
    /// 【guard 域划界（集群审查 M1 修复——happy-path 4002 消除面）】本方法**不再
    /// 获取会话租约 guard**：路由事实以 assignment 行 CAS 为准（本文件头部声明），
    /// guard 域只服务两个语义——run 侧执行互斥（NodeScopedSessionLease 600s）与
    /// takeover 仲裁门①。原实现 assign 后 acquire(target, 30s) 会挡住目标节点自身
    /// 随后的首个 run acquire（桥接防重入对未过期 current 一律拒绝——无论 owner
    /// 是否自己）→ 集群态每次新建/过期重指派后的 POST /run 都落 4002「会话已有
    /// 活跃 run」。protective 窗口不回退：新落行的 30s 新鲜度本身就让 takeover 的
    /// `!expired && !gone` 前提不成立（行是路由主事实）；带 run 的接管仍由 run
    /// guard（600s）在门① 仲裁。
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
            return Err(AppError::Internal(
                "路由不可用：无携带节点 UUID 的存活节点可路由".into(),
            ));
        };
        // 行写入走乐观锁 CAS（write_assignment）：false = 他节点已并发落新鲜行，读回采用。
        // 两轮均未收敛 = 持续外部写入竞争，报错交客户端重试。
        for _round in 0..2 {
            if self.write_assignment(session_id, target).await? {
                return Ok(target);
            }
            // CAS 未命中：并发方（assign/takeover 赢家）已写入新鲜行——读回其事实采用
            if let Some(m) = self.row(session_id).await? {
                return Ok(m.node_id);
            }
        }
        Err(AppError::Internal(
            "assignment 并发竞争两轮未收敛（持续外部写入），请重试".into(),
        ))
    }

    /// 会话执行节点（M1/M2 跨节点寻址事实源）：未过期 guard 的持有者（节点 UUID
    /// 口径）。run 进行中 owner=执行节点（600s 执行 guard）；空闲 sticky 期 owner=
    /// 最近执行节点遗留 guard 过期后为 None（sticky 面退回 assignment 行）。None =
    /// 全集群无有效 guard。
    pub async fn lease_holder(&self, session_id: Uuid) -> AppResult<Option<Uuid>> {
        self.lease.holder(session_id).await
    }

    /// 周期接管扫描（集群审查 M4 接线——后台回路调用面）：枚举 assignment 行已
    /// 过期的会话并逐行尝试 [`takeover`](Self::takeover)（互斥双门在 takeover 内
    /// 行级仲裁；他人有效 run guard 持有期间被门① 挡下即跳过——宕机执行节点带
    /// 600s run guard 的接管延迟上限不变）。limit 限单轮扫描量（行多分轮消化）。
    /// 返回本轮成功接管的会话清单（接管方补写 run_interrupted 由 takeover 内执行）。
    pub async fn takeover_due(&self, limit: u64) -> AppResult<Vec<Uuid>> {
        let now = chrono::Utc::now();
        let rows: Vec<db_entities::session_assignments::Model> =
            db_entities::session_assignments::Entity::find()
                .filter(db_entities::session_assignments::Column::LeaseExpiresAt.lte(now))
                .limit(Some(limit))
                .all(self.db.conn())
                .await
                .map_err(|e| AppError::Database(format!("接管扫描查询失败：{e}")))?;
        let mut taken = Vec::new();
        for row in rows {
            match self.takeover(row.session_id).await {
                Ok(Some(_report)) => taken.push(row.session_id),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        session = %row.session_id,
                        error = %e,
                        "接管扫描单项失败（行级独立，下轮重试）"
                    );
                }
            }
        }
        Ok(taken)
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
        // 条件续租（UPDATE ... WHERE session_id AND node_id）：迟到的心跳在行已易主时
        // 不命中——不得缩短新持有者的 lease_expires_at（P3-7：按行属主限定写条件）。
        let res = db_entities::session_assignments::Entity::update_many()
            .col_expr(
                db_entities::session_assignments::Column::LeaseExpiresAt,
                Expr::val(
                    chrono::Utc::now() + chrono::Duration::from_std(self.ttl).unwrap_or_default(),
                ),
            )
            .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
            .filter(db_entities::session_assignments::Column::NodeId.eq(self.self_node_uuid))
            .exec(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("续租失败：{e}")))?;
        if res.rows_affected == 0 {
            tracing::debug!(session = %session_id, "心跳续租未命中（行已易主），放弃续期");
        }
        Ok(())
    }

    /// 宕机接管（任一节点可调）：assignment 过期或节点失联 → 接管互斥双门：
    /// ① lease acquire 仲裁（他人持有效 guard 即放弃）；
    /// ② assignment 行 CAS 抢占（并发 takeover 只一个赢家）；
    /// 双门皆胜才补写 run_interrupted（仅由赢家执行）→ 行已指向本节点。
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
        // 接管互斥门①（acquire 仲裁）：他人持有效 guard（未过期）即放弃——分区场景
        // 旧节点可能仍在跑，此刻写行接管 = 双主。代价：接管检测窗口 =
        // max(assignment TTL, lease guard TTL) + 检测周期（两者 TTL 同源同值，保守正确）。
        // 经桥接防重入语义：本节点 run 持有效 600s guard 的同 owner 重入同样被拒
        // （评审 I-2——直调框架 store 会被重授予放行，随后尾部 release 挂断活 run
        // 租约形成双主窗口；自建版"同 owner 重入不计数"语义经桥接保持）。
        let Some(guard) = self
            .lease
            .acquire(session_id, self.self_node_uuid, self.ttl)
            .await?
        else {
            tracing::warn!(
                session = %session_id,
                previous = %m.node_id,
                "接管放弃：会话租约 guard 仍被有效持有（他节点未释放/本节点 run 持有——分区/迟续场景），待其过期后重试"
            );
            return Ok(None);
        };
        // 接管互斥门②（行 CAS）：单轮抢占，未命中 = 他节点已并发变更该行（并发
        // takeover 赢家或 assign 重指派）——接管前提失效。释放刚抢的 guard（软释放
        // expires_at=now，并发方的执行路径 acquire 立即可抢）后放弃；release 失败
        // 仅把收敛推迟一个 TTL，无正确性影响。
        if !self
            .write_assignment(session_id, self.self_node_uuid)
            .await?
        {
            let _ = self.lease.release(guard).await;
            tracing::warn!(
                session = %session_id,
                previous = %m.node_id,
                "接管放弃：assignment 行已被并发变更（他节点已接管/重指派），本节点 guard 已软释放"
            );
            return Ok(None);
        }
        // §4.1 映射：非优雅宕机由接管方取得租约后补写 run_interrupted。
        // TranscriptStore 单写者约定的接管例外：宕机场景原写入者已死、无法经正常
        // 执行路径补写，接管方代写隐式合法；分区场景（旧节点活着持 guard）已被门①
        // acquire 仲裁挡下、根本走不到此处——双写不可能。
        let interrupted = self.run_in_progress(session_id).await?;
        if interrupted {
            let meta = serde_json::json!({
                "reason": "node_failure",
                "previous_node": m.node_id.to_string(),
                "generation": m.generation + 1, // 接管落行后的新 fencing token（行 CAS 已 +1）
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
        // 接管遗留 guard 释放通道（Task 11 硬要求②："30s 内新 run 4002"的消除面）：
        // guard 的互斥仲裁职责在门① 已完成（过期前提确认），落行成功即让渡——尾部
        // 软释放（expires_at=now），接管节点上的首个 run acquire 立即可抢占过期行，
        // 不再被 takeover 遗留 guard（本 acquire 写入的 30s TTL）顶成 4002。并发
        // takeover 面不变：释放后他节点 takeover 门① 可重新抢占（run_in_progress
        // 已翻 false 不再补写），行 CAS + fencing generation 保单调正确（V1 无周期
        // takeover 调用方，实际漂移面不触发；注释语义备二期接线）。release 失败仅
        // 把本节点首个 run 的可达性推迟一个 TTL（guard 30s 过期自愈），无正确性影响。
        // 同节点活 run 前提由门① 桥接防重入排除（本节点 run 持 guard 时 takeover 已
        // 放弃、走不到尾部——评审 I-2）：此处释放的只可能是接管来的过期域 guard。
        let _ = self.lease.release(guard).await;
        Ok(Some(TakeoverReport {
            interrupted,
            new_node: self.self_node_uuid,
            new_addr: self.self_node_addr.clone(),
        }))
    }

    /// 307 重定向目标：节点业务地址（节点 UUID → live 视图 → nodes 表兜底）。
    pub async fn live_addr(&self, node_uuid: Uuid) -> Option<String> {
        // nil UUID 短路：live 视图里 uuid 非法的行经 unwrap_or_default 折叠为 nil，
        // 不短路会与之误匹配（撞默认值假命中）
        if node_uuid.is_nil() {
            return None;
        }
        let nodes = self.view.live_nodes().await;
        if let Some(addr) = nodes.iter().find_map(|v| {
            let parsed = Uuid::parse_str(&v.uuid).ok()?;
            (parsed == node_uuid).then(|| v.addr.clone())
        }) {
            return Some(addr);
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
    /// 已知窗口限制（P2-3 登记）：只看尾部 64 条——长 run 且尾部 64 条全是 MESSAGE 类
    /// 事件时，RUN_STARTED 被截在窗外，进行中 run 会被误判为"无 run"→ 接管不补写
    /// run_interrupted。后果是缺一条审计补写记录（漏报），不是双主：接管互斥门
    /// （acquire + 行 CAS）与补写解耦，判定失误不放大为互斥破缺。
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

    /// upsert assignment（乐观锁 CAS：`SET generation = generation + 1, node_id = ?,
    /// lease_expires_at = ? WHERE session_id = ? AND generation = ?`，按旧 generation
    /// 比较——generation 单调递增，接管 fencing 的事实源；节点键为节点 UUID）。
    /// 返回 false = CAS 未命中 / 并发插入冲突：他节点已并发变更该行（另一 takeover/
    /// assign 赢家已落行），调用方不得再补写或覆盖该决策（P1-1/P1-2 接管互斥门的行锁）。
    async fn write_assignment(&self, session_id: Uuid, node_id: Uuid) -> AppResult<bool> {
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::from_std(self.ttl).unwrap_or_default();
        let Some(m) = self.row(session_id).await? else {
            let ins = db_entities::session_assignments::ActiveModel {
                session_id: Set(session_id),
                node_id: Set(node_id),
                lease_expires_at: Set(expires),
                generation: Set(1),
            };
            return match ins.insert(self.db.conn()).await {
                Ok(_) => Ok(true),
                // 并发插入冲突（他方已建行，同 assign 竞态）：视同 CAS 未命中
                Err(e) if is_unique_violation(&e) => Ok(false),
                Err(e) => Err(AppError::Database(format!("assignment 插入失败：{e}"))),
            };
        };
        let res = db_entities::session_assignments::Entity::update_many()
            .col_expr(
                db_entities::session_assignments::Column::Generation,
                Expr::col(db_entities::session_assignments::Column::Generation).add(1),
            )
            .col_expr(
                db_entities::session_assignments::Column::NodeId,
                Expr::val(node_id),
            )
            .col_expr(
                db_entities::session_assignments::Column::LeaseExpiresAt,
                Expr::val(expires),
            )
            .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
            .filter(db_entities::session_assignments::Column::Generation.eq(m.generation))
            .exec(self.db.conn())
            .await
            .map_err(|e| AppError::Database(format!("assignment 更新失败：{e}")))?;
        Ok(res.rows_affected == 1)
    }
}

/// 唯一冲突判别（自建租约层同款三库文案匹配；本 crate 仅 assignment 首插竞态一处使用）。
fn is_unique_violation(e: &sea_orm::DbErr) -> bool {
    let s = e.to_string().to_lowercase();
    s.contains("unique") || s.contains("duplicate")
}
