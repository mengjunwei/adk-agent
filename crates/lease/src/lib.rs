//! 通用分布式租约：DB CAS + 单调 generation（fencing token）（设计 §1.2、§3.1）。
//! 纪律：**全系统互斥的唯一出口**（kv-core 无 Lock trait，消除双轨）；
//! solo 下落 SQLite 同样成立（写池=1 天然串行化 CAS）；
//! 规避 Redlock 时钟漂移缺陷——权威在 DB 事务与 generation 比较，不在时钟。
//! 消费方持有的 generation 必须随写路径传递（如 session_events 写入的会话租约），
//! 消费端校验 generation 即可拒绝旧持有者的迟到写入（fencing 本义）。
//! 行保留纪律：软释放使 leases 表行永不删除——每 distinct key 一行可被 CAS 复用
//! （按 acquire 次数不增长），但按 distinct key 数单调增长。这是 fencing 单调性
//! 的必要代价：消费方 key 基数须有界或由上层复用 key 命名；无界基数 key 场景
//! （如 sess/<uuid>）需后续 GC/sweeper 任务兜底，本 crate 暂无 GC 入口。
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, ExprTrait, QueryFilter};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 持有的租约凭据：generation 是 fencing token，随写路径传递给消费端校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseGuard {
    pub key: String,
    pub owner: String,
    pub generation: i64,
}

pub struct LeaseStore {
    db: db_core::Database,
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

fn to_chrono(ttl: Duration) -> TimeDelta {
    TimeDelta::from_std(ttl).unwrap_or_else(|_| TimeDelta::seconds(60))
}

impl LeaseStore {
    pub fn new(db: db_core::Database) -> Self {
        Self { db }
    }

    /// 获取租约：返回 None = 他人持有未过期（调用方退避重试）。
    ///
    /// 竞态语义：无主→INSERT(generation=1)；过期→条件 UPDATE（WHERE generation=
    /// 旧值）抢占为 generation+1；INSERT 唯一冲突或 CAS 未命中→重试一轮，两轮
    /// 均未成功返回 None。重入不计数：同 owner 重复 acquire 同样返回 None，
    /// 续期请走 renew。
    pub async fn acquire(
        &self,
        key: &str,
        owner: &str,
        ttl: Duration,
    ) -> AppResult<Option<LeaseGuard>> {
        let _probe = db_core::PoolProbe::new("lease.acquire");
        for _round in 0..2 {
            let existing = db_entities::leases::Entity::find_by_id(key)
                .one(self.db.conn())
                .await
                .map_err(db_err)?;
            let Some(row) = existing else {
                let ins = db_entities::leases::ActiveModel {
                    key: sea_orm::ActiveValue::Set(key.to_string()),
                    owner_node_id: sea_orm::ActiveValue::Set(owner.to_string()),
                    generation: sea_orm::ActiveValue::Set(1),
                    expires_at: sea_orm::ActiveValue::Set(Utc::now() + to_chrono(ttl)),
                };
                match ins.insert(self.db.conn()).await {
                    Ok(_) => {
                        return Ok(Some(LeaseGuard {
                            key: key.to_string(),
                            owner: owner.to_string(),
                            generation: 1,
                        }));
                    }
                    Err(e) => {
                        // 并发插入冲突（唯一键）→ 下一轮走抢占分支；其他错误上抛
                        if !is_unique_violation(&e) {
                            return Err(db_err(e));
                        }
                        continue;
                    }
                }
            };
            if row.expires_at > Utc::now() {
                return Ok(None); // 未过期（含同 owner 重入）：视为他人持有
            }
            // 过期抢占：CAS generation+1（fencing：旧持有者后续写入被消费端按 generation 挡住）
            let res = db_entities::leases::Entity::update_many()
                .col_expr(
                    db_entities::leases::Column::Generation,
                    Expr::col(db_entities::leases::Column::Generation).add(1),
                )
                .col_expr(
                    db_entities::leases::Column::OwnerNodeId,
                    Expr::val(owner.to_string()),
                )
                .col_expr(
                    db_entities::leases::Column::ExpiresAt,
                    Expr::val(Utc::now() + to_chrono(ttl)),
                )
                .filter(db_entities::leases::Column::Key.eq(key))
                .filter(db_entities::leases::Column::Generation.eq(row.generation))
                .exec(self.db.conn())
                .await
                .map_err(db_err)?;
            if res.rows_affected == 1 {
                return Ok(Some(LeaseGuard {
                    key: key.to_string(),
                    owner: owner.to_string(),
                    generation: row.generation + 1,
                }));
            }
            // CAS 未命中（并发抢占）：重试
        }
        Ok(None)
    }

    /// 续期：owner+generation 双校验，返回 false = 已易主（调用方必须停止写）。
    /// 注意：renew 成功本身不保证互斥——续期后租约仍可能因暂停过长被抢占，
    /// 消费端必须按 generation 校验每次写入（fencing 本义），而非仅依赖 renew 结果。
    pub async fn renew(&self, guard: &LeaseGuard, ttl: Duration) -> AppResult<bool> {
        let res = db_entities::leases::Entity::update_many()
            .col_expr(
                db_entities::leases::Column::ExpiresAt,
                Expr::val(Utc::now() + to_chrono(ttl)),
            )
            .filter(db_entities::leases::Column::Key.eq(&guard.key))
            .filter(db_entities::leases::Column::OwnerNodeId.eq(&guard.owner))
            .filter(db_entities::leases::Column::Generation.eq(guard.generation))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected == 1)
    }

    /// 主动释放（优雅关停第 3 步：释放全部租约，不等超时，设计 §5.2）。
    /// 语义：不删除行，而是把 expires_at 置为当前时刻（软释放）——重取走 CAS
    /// 抢占路径 generation+1，保证 fencing token 跨释放周期单调不回退。
    /// 不可改为 DELETE：删行后重取走 INSERT 路径 generation 重置为 1，新旧持有者
    /// 的 fencing token 不可区分，直接破坏 fencing 单调性。代价是行按 distinct
    /// key 数永久保留（见模块文档行保留纪律）。
    /// generation 校验防误释放：旧持有者的 release 在易主后未命中行（不影响新
    /// 持有者），记 warn 不报错——竞态属正常。
    pub async fn release(&self, guard: &LeaseGuard) -> AppResult<()> {
        let res = db_entities::leases::Entity::update_many()
            .col_expr(
                db_entities::leases::Column::ExpiresAt,
                Expr::val(Utc::now()),
            )
            .filter(db_entities::leases::Column::Key.eq(&guard.key))
            .filter(db_entities::leases::Column::OwnerNodeId.eq(&guard.owner))
            .filter(db_entities::leases::Column::Generation.eq(guard.generation))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            tracing::warn!(key = %guard.key, generation = guard.generation, "租约释放未命中（已易主或已回收），忽略");
        }
        Ok(())
    }

    /// 是否被持有（读池）：过期/不存在/查询失败均 false（保守）。
    pub async fn is_held(&self, key: &str) -> bool {
        let existing = db_entities::leases::Entity::find_by_id(key)
            .one(self.db.read_conn())
            .await;
        match existing {
            Ok(Some(row)) => row.expires_at > Utc::now(),
            Ok(None) => false,
            Err(e) => {
                tracing::debug!(key = key, error = %e, "租约查询失败，按未持有处理");
                false
            }
        }
    }
}

/// 三库唯一冲突判别（SQLite "UNIQUE constraint failed" / MySQL "Duplicate entry" /
/// PG "duplicate key value violates unique constraint"——三者文案都含 unique，
/// 大小写不敏感匹配；DbErr 的结构化判别在 sqlx DatabaseError 可用时优先用之）。
fn is_unique_violation(e: &sea_orm::DbErr) -> bool {
    e.to_string().to_lowercase().contains("unique")
        || e.to_string().to_lowercase().contains("duplicate")
}

/// 便捷：以 UUIDv7 生成节点默认 owner 标识（调用方可用自身稳定 node_id 替代）。
pub fn default_owner() -> String {
    Uuid::now_v7().to_string()
}
