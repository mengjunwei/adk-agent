//! telemetry：tracing 初始化与 W3C traceparent 编解码（日志/链路追踪基座）。
pub mod traceparent;

use util::{AppError, AppResult};

/// 遥测配置（等价于 config crate 的遥测段，本 crate 自定义以避免横向依赖）。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct TelemetryConfig {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
}

/// 初始化全局 tracing subscriber。重复调用返回 Err（消息注明"已初始化"），调用方可安全忽略。
/// OTLP 接入在 feature "otlp" 下启用（后续计划随 server-core 装配验证网络路径）。
pub fn init(cfg: &TelemetryConfig) -> AppResult<()> {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_new(&cfg.log_level)
        .or_else(|_| EnvFilter::try_new("info"))
        .map_err(|e| AppError::Internal(format!("日志过滤器构造失败：{e}")))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init()
        .map_err(|_| AppError::Internal("tracing 已初始化（重复调用忽略）".into()))
}
