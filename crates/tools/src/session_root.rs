//! 会话工作区根解析注入面（item229 P1 worktree 基座：五注入点 per-call 化的内核承接）。
//!
//! worktree 基座把进程级单根（`{data}/workspace`）退役为 per-call 会话根——文件
//! 工具/shell 执行器/产物落盘装饰每调用按会话解析到自己的 worktree。实现方在
//! server-core（workspace glue，持有 RootResolver 与 DB 会话→项目解析链）；内核层
//! 经本 trait 反向解耦——不依赖 L2.5 workspace crate（依赖只能向下）。
//!
//! 接口反转惯例（同 ShellExecutor/ApprovalStore 先例）：本层只定义契约，不解析、
//! 不缓存、不做路径安全（越界拒绝语义在调用方既有 resolve 链，零变化）。

use std::path::PathBuf;

/// 会话级根集合（worktree 基座 P1 语义：writable=会话 worktree，
/// read_only=项目主仓 + legacy 全局根）。
#[derive(Debug, Clone)]
pub struct SessionRootSet {
    /// 主根（缺省 cwd，可写）——会话 worktree 真根。
    pub workspace: PathBuf,
    /// 可写根集合（首位为 workspace；worktree 基座下与 workspace 同集）。
    pub writable: Vec<PathBuf>,
    /// 只读根集合（已剔除落在可写根内的冗余条目；项目主仓 .git objects 与
    /// legacy 根——旧回执/旧产物经只读通道可达）。
    pub read_only: Vec<PathBuf>,
}

/// 会话工作区根解析器（同步、每调用解析）。
///
/// `session_id` 为 adk 线面会话键（裸 UUID 或 `subagent-{uuid}` 前缀形态——归一化
/// 在实现方，两类同通道解析）。返回 None = 未装配/该会话无 worktree（会话未
/// acquire 或解析链缺席）——调用方回落固定根（legacy 根，既有行为）。
pub trait SessionRootResolver: Send + Sync {
    /// 会话完整根集合（shell 执行器 ResolvedRoots / gate cwd 校验用）。
    fn roots_for(&self, session_id: &str) -> Option<SessionRootSet>;

    /// 会话文件工具根（worktree 真根）；缺省从 [`SessionRootSet`] 派生。
    fn root_for(&self, session_id: &str) -> Option<PathBuf> {
        self.roots_for(session_id).map(|s| s.workspace)
    }
}
