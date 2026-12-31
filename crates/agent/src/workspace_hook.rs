//! run 工作区钩子（item229 P1 worktree 基座）：native run_attempt 装配段/收尾段的
//! worktree acquire/finish 接线契约。
//!
//! 实现方在 server-core（workspace glue：acquire 三态 + finish 七步 + 在飞计数，
//! 全部 git IO 经 spawn_blocking）；agent 内核只定义契约——workspace crate 是 L2.5
//! 域，依赖只能向下，agent（L2）不直接依赖它。恒启用无开关（设计 §8.1）：钩子
//! 缺席（None）= 测试形态/未装配直通（零行为，工具面回落固定根）。
//!
//! 挂点序（设计 §2.2/§2.4）：
//! - acquire 在 run 真正开始执行前（start_with_config 之前）——成功后本会话
//!   worktree 就绪，工具面 per-call 根解析（RootResolver）可达；
//! - finish 在终态事件写入**之前**（先于终态写；abort（run 未实际执行）/审批
//!   停靠/可重试失败不调——现场留 worktree 下轮接着干）；
//! - release 在 attempt 退出恒调（RAII——run_attempt 内 Drop guard 承担，含
//!   panic/取消安全退出路径）。

/// P2-B1 节点亲和读面（设计 §2.1②「宿主登记零新表」的查询侧）：会话工作区在
/// 本节点的安置形态——executor 的 claim 后回队判定消费（claim 后回队形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAffinity {
    /// 本节点已有该会话 worktree（`{data}/worktrees/{pid}/{sid}` 在盘）——本地
    /// 执行零物化，亲和的最优命中（绝不回队）。
    Local,
    /// 登记宿主节点（`projects.workspace` JSON `host_node`，cluster 装配注入的
    /// 节点 UUID 字符串）——宿主健在（nodes 表心跳新鲜）则非宿主节点回队让位。
    Host(String),
    /// 无登记（建新前/写面缺席）——本地接管（建新分支）。
    Unregistered,
}

/// 无人值守/attended 两链共用的 run 工作区钩子。
#[async_trait::async_trait]
pub trait RunWorkspace: Send + Sync {
    /// run 装配段 acquire 三态（判定与决策同 state 锁原子，设计 §2.2）：
    /// 建新（惰性主仓 init + worktree add + excluded 种子复制）/ 复用（锁内只判
    /// pending-writeback 标记，锁外补收尾重放）/ 拒绝（同会话在飞且未全取消——
    /// 「上一轮尚未结束」）。`cancel` 供「在飞已全取消」的有界等待重评估。
    /// 失败 = 本次启动被拒（调用方按不可重试收口）。
    async fn acquire(
        &self,
        session_id: &str,
        cancel: tokio_util::sync::CancellationToken,
    ) -> util::AppResult<()>;

    /// run 收尾段 finish 七步（成功/用户停止/终态失败调用，先于终态事件写入；
    /// 失败 crate 内 warn 收——收尾失败不改变 run 终态：commit 失败现场保留，
    /// 回写/推进失败标记保留下轮重放）。
    async fn finish(&self, session_id: &str, run_label: &str);

    /// attempt 退出释放在飞计数（同步内存操作——Drop guard 可直接调，幂等）。
    fn release(&self, session_id: &str);

    /// P2-B1 亲和读面（claim 后回队判定的查询侧；默认 `Unregistered`——测试
    /// fake/未升级实现直通本地接管，零行为）。**只读**：不得在判定路径建新/写
    /// 元数据（写面在 acquire，判定与建新分离防误物化）。
    async fn workspace_affinity(&self, session_id: &str) -> WorkspaceAffinity {
        let _ = session_id;
        WorkspaceAffinity::Unregistered
    }

    /// P2-C1 终态检查点上传（集群批次 2 设计 §2.3⑦，冲突矩阵集成点 1/2/3）：
    /// **终态序 = finish 七步之后、终态事件写入之前**（checkpoint 才能捕获回写后
    /// 的共享区；禁 on_finish sink 落检查点——finish 后落检查点的崩溃窗=「终态
    /// 已写无检查点」无恢复路径，规格禁此序）。挂点在 run_attempt 收尾段。
    ///
    /// - `lease_epoch` = 工作区租约世代（围栏锚）：指针 CAS 只进不退的比较键
    ///   （zombie 旧世代晚到恒拒——机制模型=框架 check_fence 同构）；实现方内部
    ///   先对象存储 put 后指针 CAS（先 S3 后指针——崩溃窗指针 stale=安全方向）。
    /// - 失败语义由调用方分路径：成功路径 Err = retryable 重排（上传重试由下一
    ///   attempt 承担）；取消/终态失败路径 Err = 降级 warn 不阻断（RPO 退化上一轮）。
    /// - 默认 no-op（测试 fake/未升级实现直通——检查点是 cluster 门控域，
    ///   `node_identity` 缺席形态整域零行为）。
    async fn upload_checkpoint(
        &self,
        session_id: &str,
        run_id: &str,
        lease_epoch: u64,
    ) -> util::AppResult<()> {
        let _ = (session_id, run_id, lease_epoch);
        Ok(())
    }
}
