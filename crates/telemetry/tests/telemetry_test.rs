use telemetry::traceparent::{format, parse};

#[test]
fn traceparent_roundtrip() {
    let ctx = parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").unwrap_or_default();
    assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(ctx.span_id, "00f067aa0ba902b7");
    assert_eq!(ctx.flags, 1);
    let out = format(&ctx);
    assert_eq!(
        out,
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
    );
}

#[test]
fn rejects_malformed_traceparent() {
    assert!(parse("00-short-short-01").is_err());
    assert!(parse("garbage").is_err());
    assert!(parse("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_err()); // 版本号非 00
}

#[test]
fn rejects_all_zero_ids() {
    // W3C 规范：全零 trace-id（32 个 '0'）与全零 span-id（16 个 '0'）非法
    assert!(parse("00-00000000000000000000000000000000-00f067aa0ba902b7-01").is_err());
    assert!(parse("00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01").is_err());
}

#[test]
fn init_accepts_minimal_config() {
    let cfg = telemetry::TelemetryConfig {
        otlp_endpoint: None,
        log_level: "info".into(),
    };
    assert!(telemetry::init(&cfg).is_ok());
}
