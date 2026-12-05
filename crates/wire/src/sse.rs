//! SSE 事件枚举（定稿 13 种，设计 §4.1）。
//! 序列化形态：`{"type":"text_delta","delta":"..."}`——tag snake_case、字段 camelCase。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

/// run 以挂起（等待审批确认）收尾时的 RunInterrupted.reason 稳定标记（C2 修复）：
/// 框架确认事件（actions.tool_confirmation 携带）使 run 以挂起结束，终态复用
/// RunInterrupted 但 reason 携带本常量——前端据此区分"挂起等待"与真实中断，
/// 挂起态不清审批卡（卡存活性延续到回填后的 resume run）。前后端两端同源对齐。
pub const RUN_HELD_REASON: &str = "等待审批确认";

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(export, tag = "type")]
pub enum SseEvent {
    RunStarted {
        run_id: String,
    },
    RunFinished {
        run_id: String,
    },
    /// SSE 流内错误复用唯一错误信封（设计 §2.5）。
    RunError {
        run_id: String,
        envelope: ErrorEnvelope,
    },
    /// 本节点优雅关停或接管方补写的中断通知。
    RunInterrupted {
        run_id: String,
        reason: String,
    },
    TextDelta {
        delta: String,
    },
    ThinkingDelta {
        delta: String,
    },
    ToolCallStarted {
        call_id: String,
        tool: String,
    },
    ToolCallFinished {
        call_id: String,
        tool: String,
        is_error: bool,
        summary: String,
    },
    /// shell 审批与确认合并（设计 §4.1）。function_call_id 是审批寻址统一键：
    /// 桥登记 pending / 决定轮询 / SSE 事件 / REST approve 回填四处同键（终审 F1
    /// 修复——此前事件不带寻址键，前端只能以 runId 回填导致放行链路断裂）。
    ApprovalRequested {
        run_id: String,
        function_call_id: String,
        tool: String,
        preview: String,
    },
    ContextUsage {
        used: u64,
        window: u64,
    },
    ContextCompacted {
        used_before: u64,
        used_after: u64,
    },
    ArtifactCreated {
        object_key: String,
        digest: String,
    },
    SteerAccepted {
        note: String,
    },
}
