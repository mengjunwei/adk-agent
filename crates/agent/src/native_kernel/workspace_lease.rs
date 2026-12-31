//! 工作区租约（P2-B2，集群批次 2 设计 §2.2）：直骑框架 `adk_core::LeaseStore`
//! （零新表——共享 `adk_leases`），全集群同项目（`workspace-project:{pid}`）最多
//! 一个活跃 run（ADR-07；同节点多会话并行不受影响——进程内 refs 计数共享租约）。
//!
//! 语义（设计 §2.2①-⑤）：
//! - **载体**：`acquire(resource, owner, ttl)` 成功者执刀；`None` = 他节点持有
//!   未过期租约；stale epoch（`lease.stale_epoch`）= renew 冲突让位。owner =
//!   节点 UUID（cluster 装配注入；solo/测试 `node_identity=None` 整域跳过——
//!   单进程在飞计数已保证串行，租约纯冗余，设计 §2.2⑤）。
//! - **refs 计数**：同节点同项目多 run 共享一份租约——进程内 slot 计数，首个
//!   run 走 store acquire（此后 renew 由心跳臂承担），后续 run refs+1 直通；
//!   最后一个 guard Drop（refs 归零）才 release + 停心跳。**同 owner 重复
//!   acquire 会 bump epoch（lease.rs:74-79 契约）**——slot 命中路径绝不再触
//!   store acquire，防共享租约的 epoch 锚自我翻转。
//! - **等待语义**（§2.2③）：acquire 撞租约 → 有界等待（25ms 重试、上限
//!   `2×TTL`——严格大于 TTL：holder 死亡时租约必在窗内过期可抢占，§2.2④ 接管
//!   语义的同构）；超限不烧 attempt 也不无限等——返回 `Requeue(backoff)` 由
//!   executor 转回队重排（`wait` 指令 Waiting 形态，与 EXHAUST 判死解耦，蓝图
//!   §9.3）。
//! - **LeaseLost**（§2.2④）：心跳臂 renew 撞 stale epoch，或租约过期
//!   （`expires_at <= now`，分区间假死检测兜底）→ `lost()` 置位 → executor
//!   主循环既有 lease_lost 路径收口（`Err("lease lost…")`，行由接管节点续写）。
//! - **释放的崩溃窗**：guard Drop 的 release 是 fire-and-forget 任务——进程死亡
//!   前未执行完时租约按 TTL 自然过期自愈（框架过期语义，安全方向）。
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

use adk_core::{Lease, LeaseStore};
use dashmap::DashMap;
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult};
use uuid::Uuid;

/// 租约资源键（设计 §2.2① 命名）：全集群同项目互斥域。
pub(crate) fn workspace_lease_resource(pid: Uuid) -> String {
    format!("workspace-project:{pid}")
}

/// acquire 撞租约的有界等待重试步长（fence.rs with_session_write_lock 同款节奏）。
const WAIT_POLL: Duration = Duration::from_millis(25);

/// 等待上限相对 TTL 的倍数：2×TTL 严格大于 TTL（§2.2③），holder 死亡必在窗内
/// 过期可抢占。
const WAIT_CAP_TTL_MULTIPLE: u32 = 2;

/// 超限回队重排的 `not_before` 延迟（poll 级——重排后由任意节点再认领重试）。
const REQUEUE_BACKOFF: Duration = Duration::from_secs(5);

/// P2-B2 acquire 结果：`Guard` = 租约在握（refs 已计）；`Requeue` = 有界等待超限
/// （holder 仍健在续租），载荷为建议回队重排的 `not_before` 延迟。
pub(crate) enum LeaseOutcome {
    Guard(WorkspaceLeaseGuard),
    Requeue(Duration),
}

/// 同节点同项目共享 slot：一份租约 + 心跳臂 + refs 计数（设计 §2.2②）。
struct LeaseSlot {
    /// 当前租约（Some = 在握；None = 已释放/未取得）。心跳臂续租后原位替换。
    lease: Mutex<Option<Lease>>,
    /// 进程内共享 refs（guard 持有计数；0 = 无在飞 run）。
    refs: AtomicUsize,
    /// 心跳臂停止信号（Drop refs 归零时取消）。
    renew_stop: CancellationToken,
    /// LeaseLost（stale epoch/过期）——executor 主循环节拍消费。
    lost: AtomicBool,
}

/// RAII 守卫：**持 slot Arc 本体**（评审 F3——按 pid 重查 slot 表在 slot 被替换
/// 时会把 refs 记到错 slot/漏判 lost；持 Arc 后 refs/lost 判定恒锚定本 guard
/// 取得的那份租约，与 map 后续演变解耦）。Drop 扣本 slot refs；归零 → 停心跳 +
/// CAS 移除（仅当 map 该键仍是本 slot）+ fire-and-forget release。
pub(crate) struct WorkspaceLeaseGuard {
    pool: Arc<WorkspaceLeasePoolInner>,
    slot: Arc<LeaseSlot>,
    pid: Uuid,
}

impl WorkspaceLeaseGuard {
    /// 当前在握租约的 fencing 世代（P2-C1 终态检查点上传的围栏锚入参——指针
    /// CAS 只进不退的比较键，workspace_hook.rs `upload_checkpoint` 契约）。
    /// `None` = 租约已被清（释放竞态/心跳臂收敛）——调用方按 lost 同径收口。
    pub fn lease_epoch(&self) -> Option<u64> {
        self.slot
            .lease
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| l.epoch)
    }

    /// LeaseLost 判定（executor 主循环节拍消费）：slot 标记置位或租约已过期。
    /// 锚定本 guard 的 slot Arc——map 中 slot 被替换（本节点重取/并发首发）不影
    /// 响本 guard 对**自己那份租约**的 lost 判定（旧 slot 心跳被停、租约按 TTL
    /// 过期 → lost 置位走既有收口，方向安全）。
    pub fn lost(&self) -> bool {
        if self.slot.lost.load(std::sync::atomic::Ordering::Acquire) {
            return true;
        }
        match self
            .slot
            .lease
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(lease) => lease.expires_at <= chrono::Utc::now(),
            None => true,
        }
    }
}

impl Drop for WorkspaceLeaseGuard {
    fn drop(&mut self) {
        // refs 回扣直接落本 slot Arc（零 map 访问——F3 竞态面根除）；归零才触
        // map 维护。**dashmap 锁序纪律**：任何 `.get()` 读守卫绝不跨 `.remove()`/
        // `.insert()`（同 shard 写锁自死锁——整 runtime 冻结面，调测实证）。
        let refs = self
            .slot
            .refs
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        if refs > 1 {
            return; // 还有在飞 run 共享本租约
        }
        self.slot.renew_stop.cancel();
        let lease = self
            .slot
            .lease
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // CAS 移除：仅当 map 该键仍是本 slot（被替换场景新 slot 归新 guard 管，
        // 绝不误删）；`remove_if` 的写锁窗口内无本线程他 map 操作，无锁序面。
        let pid_str = self.pid.to_string();
        let slot = Arc::clone(&self.slot);
        self.pool
            .slots
            .remove_if(&pid_str, |_, v| Arc::ptr_eq(v, &slot));
        if let Some(lease) = lease {
            let store = Arc::clone(&self.pool.store);
            tokio::spawn(async move {
                if let Err(e) = store.release(&lease).await {
                    // 释放失败仅留痕：租约按 TTL 过期自愈（框架过期语义，安全方向）。
                    tracing::warn!(
                        owner = %lease.owner,
                        epoch = lease.epoch,
                        error = %e,
                        "工作区租约 release 失败（TTL 过期自愈兜底）"
                    );
                }
            });
        }
    }
}

struct WorkspaceLeasePoolInner {
    store: Arc<dyn LeaseStore>,
    /// 进程内 slot 注册表（设计 §2.2② refs 计数载体；键=pid 字符串）。
    slots: DashMap<String, Arc<LeaseSlot>>,
}

/// P2-B2 工作区租约池（executor 持有一份；attended+subagent 两链共享进程内
/// refs——同节点同项目并发 run 共享租约，设计 §2.2②）。
pub(crate) struct WorkspaceLeaseManager {
    inner: Arc<WorkspaceLeasePoolInner>,
    node_identity: String,
    ttl: Duration,
    heartbeat: Duration,
    wait_cap: Duration,
}

impl WorkspaceLeaseManager {
    pub fn new(
        store: Arc<dyn LeaseStore>,
        node_identity: String,
        ttl: Duration,
        heartbeat: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(WorkspaceLeasePoolInner {
                store,
                slots: DashMap::new(),
            }),
            node_identity,
            ttl,
            heartbeat,
            wait_cap: ttl.saturating_mul(WAIT_CAP_TTL_MULTIPLE),
        }
    }

    /// run 装配段 acquire（设计 §2.2①，先于 worktree acquire）：slot 命中直通
    /// refs+1；未命中走 store acquire + 有界等待；超限返回 `Requeue`。
    pub async fn acquire(&self, pid: Uuid) -> AppResult<LeaseOutcome> {
        let pid_str = pid.to_string();
        // ① slot 命中（本节点已有同项目在飞 run 且租约新鲜）：refs+1 直通——绝不
        //    再触 store acquire（同 owner 重复 acquire bump epoch，会翻掉共享租约
        //    的围栏锚）。
        if let Some(slot) = self.inner.slots.get(&pid_str)
            && !slot.lost.load(std::sync::atomic::Ordering::Acquire)
            && slot
                .lease
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|l| l.expires_at > chrono::Utc::now())
        {
            slot.refs.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            return Ok(LeaseOutcome::Guard(WorkspaceLeaseGuard {
                pool: Arc::clone(&self.inner),
                slot: Arc::clone(&slot),
                pid,
            }));
        }
        // ② store acquire + 有界等待（25ms 步长，上限 2×TTL）。
        let deadline = tokio::time::Instant::now() + self.wait_cap;
        loop {
            match self
                .inner
                .store
                .acquire(
                    &workspace_lease_resource(pid),
                    &self.node_identity,
                    self.ttl,
                )
                .await
            {
                Ok(Some(lease)) => {
                    let slot = Arc::new(LeaseSlot {
                        lease: Mutex::new(Some(lease)),
                        refs: AtomicUsize::new(1),
                        renew_stop: CancellationToken::new(),
                        lost: AtomicBool::new(false),
                    });
                    self.spawn_renew_task(&slot);
                    if let Some(prev) = self.inner.slots.insert(pid_str.clone(), Arc::clone(&slot))
                    {
                        // 旧 slot 残留（lost/过期后被本节点重新取得）：停其心跳臂防游离。
                        prev.renew_stop.cancel();
                    }
                    return Ok(LeaseOutcome::Guard(WorkspaceLeaseGuard {
                        pool: Arc::clone(&self.inner),
                        slot: Arc::clone(&slot),
                        pid,
                    }));
                }
                Ok(None) => {
                    // 他节点持有未过期租约：25ms 重试至上限（§2.2③；holder 死亡时
                    // 其租约必在窗内过期，此处即接管抢占点）。
                    if tokio::time::Instant::now() >= deadline {
                        return Ok(LeaseOutcome::Requeue(REQUEUE_BACKOFF));
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
                Err(e) => {
                    // store 故障：retryable 上抛（executor 按可重试失败收口——与审批
                    // store 错同款 fail 语义；租约未取得不占坑）。
                    return Err(AppError::Internal(format!(
                        "工作区租约 acquire 失败：{} {}",
                        e.code, e.message
                    )));
                }
            }
        }
    }

    /// 心跳臂（设计 §2.2①，独立 task——不与泵流周期耦合）：stale epoch → `lost`
    /// 置位（executor 主循环收口）；其余错误下轮重试（DB 抖动不误判丢租）。
    fn spawn_renew_task(&self, slot: &Arc<LeaseSlot>) {
        let slot = Arc::clone(slot);
        let store = Arc::clone(&self.inner.store);
        let heartbeat = self.heartbeat;
        let ttl = self.ttl;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(heartbeat);
            loop {
                tokio::select! {
                    _ = slot.renew_stop.cancelled() => break,
                    _ = ticker.tick() => {
                        let Some(lease) = slot
                            .lease
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                        else {
                            break;
                        };
                        match store.renew(&lease, ttl).await {
                            Ok(renewed) => {
                                *slot.lease.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(renewed);
                            }
                            Err(e) if e.code == adk_core::lease::LEASE_STALE_EPOCH_CODE => {
                                // 被他节点抢占（分区间假死/超 TTL）：lost 置位，
                                // executor 主循环节拍检测后走既有 lease_lost 收口。
                                slot.lost
                                    .store(true, std::sync::atomic::Ordering::Release);
                                break;
                            }
                            Err(e) => {
                                // 瞬态 store 错误：不误判丢租，下轮重试（与框架
                                // worker heartbeat「heartbeat failed; retrying」同款）。
                                tracing::warn!(
                                    error = %e,
                                    "工作区租约续租失败（下轮心跳重试）"
                                );
                            }
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::InMemoryLeaseStore;

    fn manager(
        store: &Arc<dyn LeaseStore>,
        node: &str,
        ttl: Duration,
        heartbeat: Duration,
    ) -> WorkspaceLeaseManager {
        WorkspaceLeaseManager::new(Arc::clone(store), node.to_string(), ttl, heartbeat)
    }

    /// ② refs 共享（设计 §2.2②）：同节点同项目第二 run refs+1 直通——不触 store
    /// acquire（同 owner 重复 acquire 会 bump epoch，围栏锚不得翻转）；最后一个
    /// guard Drop 才 release。
    #[tokio::test]
    async fn slot_shared_across_guards_and_released_on_last_drop() {
        let store: Arc<dyn LeaseStore> = Arc::new(InMemoryLeaseStore::new());
        let pid = Uuid::now_v7();
        let resource = workspace_lease_resource(pid);
        let m = manager(
            &store,
            "node-a",
            Duration::from_secs(60),
            Duration::from_secs(20),
        );
        let g1 = match m
            .acquire(pid)
            .await
            .unwrap_or_else(|e| panic!("acquire1: {e}"))
        {
            LeaseOutcome::Guard(g) => g,
            LeaseOutcome::Requeue(_) => panic!("空闲资源必须直接取得"),
        };
        let epoch1 = store
            .current(&resource)
            .await
            .unwrap_or_else(|e| panic!("current: {e}"))
            .unwrap_or_else(|| panic!("g1 后租约必须在"))
            .epoch;
        let g2 = match m
            .acquire(pid)
            .await
            .unwrap_or_else(|e| panic!("acquire2: {e}"))
        {
            LeaseOutcome::Guard(g) => g,
            LeaseOutcome::Requeue(_) => panic!("slot 命中必须直通"),
        };
        let cur = store
            .current(&resource)
            .await
            .unwrap_or_else(|e| panic!("current: {e}"))
            .unwrap_or_else(|| panic!("g2 后租约必须仍在"));
        assert_eq!(
            cur.epoch, epoch1,
            "slot 命中不得再 acquire（epoch 锚不翻转）"
        );
        drop(g1);
        // 剩 g2：租约仍持有。
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            store
                .current(&resource)
                .await
                .unwrap_or_else(|e| panic!("current: {e}"))
                .is_some(),
            "refs>0 时不得 release"
        );
        drop(g2);
        // 最后一个 guard：release（fire-and-forget）→ 轮询到 None。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let cur = store
                .current(&resource)
                .await
                .unwrap_or_else(|e| panic!("current: {e}"));
            if cur.is_none() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "refs 归零必须 release（fire-and-forget 任务完成）"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// ③ 他节点持有时本节点等待；holder TTL 过期后在有界等待窗内抢占接管（设计
    /// §2.2④ 同构）。
    #[tokio::test]
    async fn takes_over_after_holder_expiry_within_wait_cap() {
        let store: Arc<dyn LeaseStore> = Arc::new(InMemoryLeaseStore::new());
        let pid = Uuid::now_v7();
        let resource = workspace_lease_resource(pid);
        store
            .acquire(&resource, "node-a", Duration::from_millis(80))
            .await
            .unwrap_or_else(|e| panic!("holder: {e}"))
            .unwrap_or_else(|| panic!("node-a 必须取得"));
        let m = manager(
            &store,
            "node-b",
            Duration::from_secs(60),
            Duration::from_secs(20),
        );
        let started = std::time::Instant::now();
        let g = match m
            .acquire(pid)
            .await
            .unwrap_or_else(|e| panic!("acquire: {e}"))
        {
            LeaseOutcome::Guard(g) => g,
            LeaseOutcome::Requeue(_) => panic!("holder 过期后必须在等待窗内接管"),
        };
        assert!(
            started.elapsed() >= Duration::from_millis(80),
            "必须在 holder 租约过期后才取得：{:?}",
            started.elapsed()
        );
        assert!(!g.lost(), "接管后租约新鲜（ttl 60s）");
    }

    /// ③' holder 持续续租（活跃 run 真在别处执行）→ 有界等待超限返回 Requeue
    /// （不无限等，设计 §2.2③；上限=2×TTL）。
    #[tokio::test]
    async fn requeues_when_holder_keeps_lease_beyond_wait_cap() {
        let store: Arc<dyn LeaseStore> = Arc::new(InMemoryLeaseStore::new());
        let pid = Uuid::now_v7();
        let resource = workspace_lease_resource(pid);
        // node-a 以短 TTL + 快速重取模拟持续续租的活跃 holder（200ms TTL、50ms
        // 重取——150ms 裕量吸收调度抖动，manager 轮询窗内恒存活）。
        let holder_store = Arc::clone(&store);
        let holder_stop = CancellationToken::new();
        let stop = holder_stop.clone();
        let holder_resource = resource.clone();
        let holder = tokio::spawn(async move {
            loop {
                if stop.is_cancelled() {
                    break;
                }
                if let Ok(Some(_)) = holder_store
                    .acquire(&holder_resource, "node-a", Duration::from_millis(200))
                    .await
                {
                    // 持有即可；到期后下一轮重取。
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        // manager TTL=100ms → 等待上限=200ms；holder 存活 → 超限 Requeue。
        // 先等 holder 首次取得（消 manager 抢跑 race——holder 未持有时 manager
        // 会立即 Guard 而非测超限面）。
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let cur = store
                .current(&resource)
                .await
                .unwrap_or_else(|e| panic!("current: {e}"));
            if cur.as_ref().is_some_and(|l| l.owner == "node-a") {
                break;
            }
            assert!(
                tokio::time::Instant::now() < wait_deadline,
                "holder 必须在 2s 内取得租约"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let m = manager(
            &store,
            "node-b",
            Duration::from_millis(100),
            Duration::from_millis(20),
        );
        let out = m
            .acquire(pid)
            .await
            .unwrap_or_else(|e| panic!("acquire: {e}"));
        assert!(
            matches!(out, LeaseOutcome::Requeue(_)),
            "holder 持续持有必须超限 Requeue（不无限等）"
        );
        holder_stop.cancel();
        holder.abort();
    }

    /// LeaseLost 判定：ttl 过期（无续租方）→ lost() 置位（executor 主循环收口
    /// 面的判定输入，设计 §2.2④）。
    #[tokio::test]
    async fn guard_reports_lost_after_ttl_expiry() {
        let store: Arc<dyn LeaseStore> = Arc::new(InMemoryLeaseStore::new());
        let pid = Uuid::now_v7();
        // ttl 80ms ≪ heartbeat 10s：心跳臂远未触发，过期即 lost（分区间假死检测
        // 兜底分支）。
        let m = manager(
            &store,
            "node-b",
            Duration::from_millis(80),
            Duration::from_secs(10),
        );
        let g = match m
            .acquire(pid)
            .await
            .unwrap_or_else(|e| panic!("acquire: {e}"))
        {
            LeaseOutcome::Guard(g) => g,
            LeaseOutcome::Requeue(_) => panic!("空闲资源必须直接取得"),
        };
        assert!(!g.lost(), "刚取得必须未 lost");
        tokio::time::sleep(Duration::from_millis(140)).await;
        assert!(g.lost(), "ttl 过期必须 lost（executor 主循环节拍消费）");
    }
}
