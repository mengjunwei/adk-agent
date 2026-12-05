//! Run 登记：单会话单活跃 run（§4.1 运行行）。
//! 契约 A：steer/cancel/approve 由 agent::AgentService 以 (tenant_id, owner_user_id, session_id)
//! 寻址，审批/ask 回填由 approval::ApprovalGateImpl 承接（Task 9）——注册表只承担
//! "单活跃"簿记与关停窗口的取消广播。
use std::collections::HashMap;
use std::sync::Mutex;
use util::{AppError, AppResult};
use uuid::Uuid;

pub struct ActiveRun {
    pub run_id: Uuid,
    pub session_id: Uuid,
}

#[derive(Default)]
pub struct RunRegistry {
    /// run_id -> 活跃 run
    runs: Mutex<HashMap<Uuid, ActiveRun>>,
    /// session_id -> run_id（单活跃约束）
    by_session: Mutex<HashMap<Uuid, Uuid>>,
}

impl RunRegistry {
    pub fn assert_idle(&self, session_id: Uuid) -> AppResult<()> {
        let m = self
            .by_session
            .lock()
            .map_err(|_| AppError::Internal("run 注册表锁中毒".into()))?;
        if m.contains_key(&session_id) {
            return Err(AppError::Conflict("会话已有进行中的 run".into()));
        }
        Ok(())
    }

    pub fn register(&self, run: ActiveRun) {
        let sid = run.session_id;
        let rid = run.run_id;
        if let Ok(mut m) = self.by_session.lock() {
            m.insert(sid, rid);
        }
        if let Ok(mut m) = self.runs.lock() {
            m.insert(rid, run);
        }
    }

    pub fn remove(&self, run_id: Uuid) {
        let session_to_clean = {
            let Ok(mut m) = self.runs.lock() else { return };
            m.remove(&run_id).map(|run| run.session_id)
        };
        if let Some(sid) = session_to_clean
            && let Ok(mut s) = self.by_session.lock()
            && s.get(&sid).copied() == Some(run_id)
        {
            s.remove(&sid);
        }
    }

    /// 关停窗口：取全部活跃会话（调用方逐一经 AgentService::cancel 发取消，§5.2 第 1 步）。
    pub fn active_sessions(&self) -> Vec<Uuid> {
        self.by_session
            .lock()
            .map(|m| m.values().copied().collect())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.lock().map(|m| m.is_empty()).unwrap_or(true)
    }
}
