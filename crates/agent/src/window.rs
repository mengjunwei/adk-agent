//! 动态窗口槽 + usage 种子（best-practices §3.5/§3.6，P2）。
//!
//! - `SharedWindowSlot`：assemble 每次解析模型后写入当前窗口，
//!   `get_context_remaining` 工具的 `WindowProvider` 闭包读取（全局单值，
//!   多会话并发 run 时为"最近一次 assemble 的窗口"，best-effort，登记于工具文档）。
//! - `USAGE_SEED_KEY`：pump 出口把 provider 上报的 token 占用持久化到 session
//!   state（append_event 携带 state_delta → codec 行落库 → 下次 load 重放），
//!   下个 run 的预压缩器读它——跨进程/重启存活（优于 cortex 进程内 SharedWindowState）。
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// 窗口槽快照（最近一次 assemble 的模型窗口）。
#[derive(Debug, Clone, Copy)]
pub struct WindowSeed {
    pub context_window: u64,
    pub model_id: Uuid,
}

pub type SharedWindowSlot = Arc<Mutex<Option<WindowSeed>>>;

pub fn new_window_slot() -> SharedWindowSlot {
    Arc::new(Mutex::new(None))
}

pub fn write_window_slot(slot: &SharedWindowSlot, seed: WindowSeed) {
    *slot.lock().unwrap_or_else(|po| po.into_inner()) = Some(seed);
}

pub fn read_window_slot(slot: &SharedWindowSlot) -> Option<WindowSeed> {
    *slot.lock().unwrap_or_else(|po| po.into_inner())
}

/// session state 里的 usage 种子键（无 app:/user: 前缀 → 会话内作用域）。
pub const USAGE_SEED_KEY: &str = "ctx_usage_seed";

/// 种子值形态：{"total": i32, "window": u64, "run_id": String, "at": 秒时间戳}。
pub fn usage_seed_value(total: i64, window: u64, run_id: &str, at_unix: i64) -> serde_json::Value {
    serde_json::json!({
        "total": total,
        "window": window,
        "run_id": run_id,
        "at": at_unix,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_slot_initial_none_then_write_read() {
        let slot = new_window_slot();
        assert!(read_window_slot(&slot).is_none(), "初始为 None");
        write_window_slot(
            &slot,
            WindowSeed {
                context_window: 128_000,
                model_id: Uuid::now_v7(),
            },
        );
        let got = read_window_slot(&slot).unwrap_or_else(|| panic!("写入后读到 Some"));
        assert_eq!(got.context_window, 128_000);
    }

    #[test]
    fn usage_seed_value_shape() {
        let v = usage_seed_value(500_000, 1_000_000, "run-x", 1_700_000_000);
        assert_eq!(v["total"], 500_000);
        assert_eq!(v["window"], 1_000_000);
        assert_eq!(v["run_id"], "run-x");
        assert_eq!(v["at"], 1_700_000_000);
    }
}
