//! telemetry：tracing 初始化与 W3C traceparent 编解码（日志/链路追踪基座）。
pub mod traceparent;

use tracing_subscriber::EnvFilter;
use util::{AppError, AppResult};

/// 遥测配置（等价于 config crate 的遥测段，本 crate 自定义以避免横向依赖）。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct TelemetryConfig {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
}

/// 选择日志过滤器：环境变量 `RUST_LOG` 非空时优先经 `EnvFilter::try_from_default_env()`
/// 装载（支持 `RUST_LOG=info,sea_orm=debug` 这类指令串）；未设/空/非法回退 `cfg.log_level`，
/// 再回退 `info`。
fn build_env_filter(cfg_level: &str) -> AppResult<EnvFilter> {
    let env_log = std::env::var("RUST_LOG").ok();
    select_env_filter(env_log.as_deref(), cfg_level, || {
        EnvFilter::try_from_default_env().map_err(|e| e.to_string())
    })
}

/// 纯选择逻辑（生产与单测共用；`try_env` 在真实路径即 `EnvFilter::try_from_default_env`）。
fn select_env_filter<E: std::fmt::Display>(
    env_log: Option<&str>,
    cfg_level: &str,
    try_env: impl FnOnce() -> Result<EnvFilter, E>,
) -> AppResult<EnvFilter> {
    if env_log.map(str::trim).is_some_and(|s| !s.is_empty())
        && let Ok(filter) = try_env()
    {
        return Ok(filter);
    }
    EnvFilter::try_new(cfg_level)
        .or_else(|_| EnvFilter::try_new("info"))
        .map_err(|e| AppError::Internal(format!("日志过滤器构造失败：{e}")))
}

/// 初始化全局 tracing subscriber。重复调用返回 Err（消息注明"已初始化"），调用方可安全忽略。
/// OTLP 接入在 feature "otlp" 下启用（后续计划随 server-core 装配验证网络路径）。
pub fn init(cfg: &TelemetryConfig) -> AppResult<()> {
    let filter = build_env_filter(&cfg.log_level)?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init()
        .map_err(|_| AppError::Internal("tracing 已初始化（重复调用忽略）".into()))
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// env 变更串行锁（防并发污染其他读环境变量的测试）。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvRestore {
        prev: Option<String>,
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            // SAFETY: ENV_LOCK 全程持有（本 guard 生命周期严格在锁 guard 之内），
            // 本 crate 内无其他并发 env 读写者。
            unsafe { restore_env(&self.prev) };
        }
    }

    #[allow(unsafe_code)]
    unsafe fn set_env(value: &str) {
        // SAFETY: 调用方持有 ENV_LOCK 且该进程内仅本测试模块写 RUST_LOG。
        unsafe { std::env::set_var("RUST_LOG", value) };
    }

    #[allow(unsafe_code)]
    unsafe fn remove_env() {
        // SAFETY: 调用方持有 ENV_LOCK。
        unsafe { std::env::remove_var("RUST_LOG") };
    }

    #[allow(unsafe_code)]
    unsafe fn restore_env(prev: &Option<String>) {
        match prev {
            Some(v) => unsafe { set_env(v) },
            None => unsafe { remove_env() },
        }
    }

    #[test]
    fn rust_log_env_overrides_cfg_log_level() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var("RUST_LOG").ok();
        let _restore = EnvRestore { prev };
        unsafe { set_env("info,sea_orm=debug") };
        let filter = build_env_filter("warn").unwrap_or_else(|e| panic!("过滤器构造失败: {e}"));
        let rendered = filter.to_string();
        assert!(
            rendered.contains("sea_orm=debug"),
            "RUST_LOG 指令串应生效: {rendered}"
        );
        assert!(
            rendered.split(',').any(|part| part.trim() == "info"),
            "全局级别应取 RUST_LOG=info: {rendered}"
        );
    }

    #[test]
    fn rust_log_missing_or_invalid_falls_back_to_cfg_level() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var("RUST_LOG").ok();
        let _restore = EnvRestore { prev };

        unsafe { remove_env() };
        let f = build_env_filter("debug").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(f.to_string(), "debug", "未设 RUST_LOG 回退 cfg.log_level");

        unsafe { set_env("   ") };
        let f = build_env_filter("warn").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(f.to_string(), "warn", "空白 RUST_LOG 回退 cfg.log_level");

        // 非法指令（直接调 try_from_default_env 会 Err）回退 cfg.log_level
        unsafe { set_env("sea_orm=notalevel") };
        assert!(
            EnvFilter::try_from_default_env().is_err(),
            "前提：该串会被 EnvFilter 判非法"
        );
        let f = build_env_filter("warn,telemetry=trace").unwrap_or_else(|e| panic!("{e}"));
        assert!(
            f.to_string().contains("warn") && f.to_string().contains("telemetry=trace"),
            "非法 RUST_LOG 回退 cfg.log_level: {f}"
        );
    }

    #[test]
    fn select_filter_pure_fallback_chain() {
        let picked = select_env_filter(Some("debug,foo=trace"), "info", || {
            Ok::<EnvFilter, String>(EnvFilter::from("debug,foo=trace"))
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            picked.to_string().contains("foo=trace") && picked.to_string().contains("debug"),
            "{picked}"
        );

        let bad_cfg = select_env_filter(None, "foo=notalevel", || {
            Ok::<EnvFilter, String>(EnvFilter::from("info"))
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(bad_cfg.to_string(), "info", "cfg_level 也非法时兜底 info");
    }
}
