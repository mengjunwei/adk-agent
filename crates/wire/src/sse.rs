//! SSE 事件枚举（定稿 13 种，设计 §4.1）。
//! 序列化形态：`{"type":"text_delta","delta":"..."}`——tag snake_case、字段 camelCase。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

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
    /// shell 审批与确认合并（设计 §4.1）。
    ApprovalRequested {
        run_id: String,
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
