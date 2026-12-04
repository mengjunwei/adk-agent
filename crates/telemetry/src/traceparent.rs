//! W3C Trace Context traceparent 编解码（跨节点传播由 bus 执行注入/提取）。
use util::{AppError, AppResult};

/// traceparent 三段载荷：trace_id(32 hex) + span_id(16 hex) + flags(2 hex)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TraceContext {
    pub trace_id: String, // 32 hex
    pub span_id: String,  // 16 hex
    pub flags: u8,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// 解析 W3C traceparent（格式：`00-{32hex}-{16hex}-{2hex}`，仅接受版本 00）。
pub fn parse(s: &str) -> AppResult<TraceContext> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 4 || parts[0] != "00" {
        return Err(AppError::Invalid("traceparent 格式非法".into()));
    }
    let (trace_id, span_id, flags_hex) = (parts[1], parts[2], parts[3]);
    if trace_id.len() != 32
        || !is_hex(trace_id)
        || span_id.len() != 16
        || !is_hex(span_id)
        || flags_hex.len() != 2
        || !is_hex(flags_hex)
    {
        return Err(AppError::Invalid("traceparent 字段长度/字符非法".into()));
    }
    // W3C 规范：全零 trace-id 与全零 span-id 均为非法值
    if trace_id.chars().all(|c| c == '0') || span_id.chars().all(|c| c == '0') {
        return Err(AppError::Invalid(
            "traceparent 全零 trace-id/span-id 非法".into(),
        ));
    }
    let flags = u8::from_str_radix(flags_hex, 16)
        .map_err(|_| AppError::Invalid("traceparent flags 非法".into()))?;
    Ok(TraceContext {
        trace_id: trace_id.into(),
        span_id: span_id.into(),
        flags,
    })
}

/// 编码为 W3C traceparent 字符串（flags 固定两位十六进制输出）。
pub fn format(ctx: &TraceContext) -> String {
    format!("00-{}-{}-{:02x}", ctx.trace_id, ctx.span_id, ctx.flags)
}
