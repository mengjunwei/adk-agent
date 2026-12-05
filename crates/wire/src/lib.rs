//! 对外协议 crate：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION（前后端唯一类型源）。
pub mod dto;

pub use dto::{
    ApprovalDecision, AskAnswerRequest, CapabilityReport, Envelope, EventDto, LoginRequest,
    McpServerDto, McpServerUpsert, ModelCapabilities, ModelDto, ModelUpsert, Page, PairingCode,
    ProbeResult, ProviderDto, ProviderUpsert, RunMessage, RunRequest, SessionDto, SessionPatch,
    SessionSettings, SteerRequest, TokenPair, UploadAck,
};
