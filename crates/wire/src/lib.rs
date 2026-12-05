//! 对外协议 crate：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION（前后端唯一类型源）。
pub mod dto;
pub mod export;
pub mod sse;

/// wire 协议版本（N-1 滚动升级协商用，设计 §4.2）。
pub const PROTOCOL_VERSION: u32 = 1;

pub use dto::{
    ApprovalDecision, AskAnswerRequest, CapabilityReport, Envelope, EventDto, LoginRequest,
    McpServerDto, McpServerUpsert, ModelCapabilities, ModelDto, ModelUpsert, Page, PairingCode,
    ProbeResult, ProviderDto, ProviderUpsert, RunMessage, RunRequest, SessionDto, SessionPatch,
    SessionSettings, SteerRequest, TokenPair, UploadAck,
};
pub use sse::{RUN_HELD_REASON, SseEvent};
