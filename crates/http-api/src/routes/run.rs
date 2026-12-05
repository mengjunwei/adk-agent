//! Run 登记：单会话单活跃 run（§4.1 运行行）。
//! 契约 A：steer/cancel/approve 由 agent::AgentService 以 (tenant_id, owner_user_id, session_id)
//! 寻址，审批/ask 回填由 approval::ApprovalGateImpl 承接（Task 9）——注册表只承担
//! "单活跃"簿记与关停窗口的取消广播。
//! 审查 I-2：原 assert_idle + register 两步分离存在 TOCTOU（并发双 run 双双通过
//! 空闲检查），合并为单锁 check-and-insert 的 register_or_fail 原子完成。
use std::collections::HashMap;
use std::sync::Mutex;
use util::{AppError, AppResult};
use uuid::Uuid;

pub struct ActiveRun {
    pub run_id: Uuid,
    pub session_id: Uuid,
}

/// 簿记双表：run_id -> 活跃 run；session_id -> run_id（单活跃约束）。
/// 单锁保护（原子性来源）。
#[derive(Default)]
struct Books {
    runs: HashMap<Uuid, ActiveRun>,
    by_session: HashMap<Uuid, Uuid>,
}

#[derive(Default)]
pub struct RunRegistry {
    books: Mutex<Books>,
}

impl RunRegistry {
    /// 原子登记（审查 I-2）：同持锁 check-and-insert；会话已有活跃 run → Conflict。
    pub fn register_or_fail(&self, session_id: Uuid, run_id: Uuid) -> AppResult<()> {
        let mut b = self
            .books
            .lock()
            .map_err(|_| AppError::Internal("run 注册表锁中毒".into()))?;
        if b.by_session.contains_key(&session_id) {
            return Err(AppError::Conflict("会话已有进行中的 run".into()));
        }
        b.by_session.insert(session_id, run_id);
        b.runs.insert(run_id, ActiveRun { run_id, session_id });
        Ok(())
    }

    /// 收尾摘除（幂等；仅当会话仍指向该 run 时清理映射）。
    pub fn remove(&self, run_id: Uuid) {
        let Ok(mut b) = self.books.lock() else { return };
        if let Some(run) = b.runs.remove(&run_id)
            && b.by_session.get(&run.session_id).copied() == Some(run_id)
        {
            b.by_session.remove(&run.session_id);
        }
    }

    /// 关停窗口：取全部活跃会话（调用方逐一经 AgentService::cancel 发取消，§5.2 第 1 步）。
    /// by_session 键即 session_id——旧实现 values() 返回的是 run_id，与关停按会话
    /// 寻址（契约 A）不符，新测试暴露后顺带修正。
    pub fn active_sessions(&self) -> Vec<Uuid> {
        self.books
            .lock()
            .map(|b| b.by_session.keys().copied().collect())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.books.lock().map(|b| b.runs.is_empty()).unwrap_or(true)
    }
}
