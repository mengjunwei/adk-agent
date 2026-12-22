//! 会话运行时：per-session Runner 缓存 + 模型变化重建 + 会话互斥视图。
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use llm::ResolvedModel;
use uuid::Uuid;

use crate::deps::{AgentDeps, RunInput};

/// 单会话运行时（会话互斥：同一 session_id 同时最多一个活跃 run）。
pub struct SessionRuntime {
    pub session_id: Uuid,
    pub model_id: Uuid,
    pub runner: Arc<adk_runner::Runner>,
    pub run_token: Option<String>,
    /// 本轮 run 是否被 cancel() 触发过（adk 取消检查点静默收流，run 侧据此发 RunInterrupted）。
    pub cancelled: bool,
    pub lease: Option<crate::deps::SessionLeaseGuard>,
    /// 本轮 attended durable run id（HA H2）：Some 时 cancel 面同步落
    /// request_cancel（执行节点宕机后取消不丢、他节点不复活已取消 run）。
    /// None=未镜像（attended 域关闭/降级放行）。
    pub attended_run_id: Option<String>,
}

impl SessionRuntime {
    pub fn is_busy(&self) -> bool {
        self.run_token.is_some()
    }
}

/// 进程内会话视图（DashMap；跨进程由框架 LeaseStore 桥接兜底）。
#[derive(Default)]
pub struct SessionTable {
    map: DashMap<Uuid, SessionRuntime>,
}

impl SessionTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(
        &self,
        session_id: Uuid,
    ) -> Option<dashmap::mapref::one::Ref<'_, Uuid, SessionRuntime>> {
        self.map.get(&session_id)
    }

    pub fn insert(&self, rt: SessionRuntime) {
        self.map.insert(rt.session_id, rt);
    }

    pub fn remove(&self, session_id: Uuid) -> Option<SessionRuntime> {
        self.map.remove(&session_id).map(|(_, v)| v)
    }

    pub fn with_mut<R>(
        &self,
        session_id: Uuid,
        f: impl FnOnce(&mut SessionRuntime) -> R,
    ) -> Option<R> {
        self.map.get_mut(&session_id).map(|mut e| f(&mut e))
    }
}

/// run 互斥结果。
pub enum RunAdmit {
    Admitted { run_token: String },
    Busy,
    LeaseHeld,
}

/// 一次 run 的输入解析结果（供 Task 9 主循环消费）。
pub struct PreparedRun {
    pub input: RunInput,
    pub model: ResolvedModel,
    pub duration: Duration,
}

/// 会话面服务骨架（run/steer/cancel/approve；事件翻译与 transcript 落库在 Task 9 完成）。
pub struct AgentService {
    deps: Arc<AgentDeps>,
    /// Arc 包装（F-3：lost watcher 后台任务需 'static 捕获会话表做 interrupt——
    /// 表本体共享同一 DashMap，Arc 只是句柄复制）。
    runtimes: Arc<SessionTable>,
}

impl AgentService {
    /// 装配：deps 持有全部外部依赖，runtimes 为进程内 per-session 缓存。
    pub fn new(deps: AgentDeps) -> Self {
        Self {
            deps: Arc::new(deps),
            runtimes: Arc::new(SessionTable::new()),
        }
    }

    pub fn deps(&self) -> &Arc<AgentDeps> {
        &self.deps
    }

    pub fn runtimes(&self) -> &SessionTable {
        &self.runtimes
    }

    /// Arc 句柄（F-3：lost watcher 后台任务的 'static 捕获面——crate 内消费）。
    pub(crate) fn runtime_table(&self) -> Arc<SessionTable> {
        Arc::clone(&self.runtimes)
    }
}
