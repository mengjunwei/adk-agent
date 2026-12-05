use wire::dto::*;

#[test]
fn envelope_wraps_data_in_camel_case() {
    let env = Envelope::ok(42i32);
    let json = serde_json::to_value(&env).unwrap_or_default();
    assert_eq!(json["code"], 0);
    assert!(json.get("message").is_some());
    assert_eq!(json["data"], 42);
    // TODO(task-3): wire::sse 模块在 Task 3 才存在，以下 8 行届时恢复
    // 错误信封复用 util::ErrorEnvelope 结构
    // let err = wire::sse::SseEvent::RunError {
    //     run_id: "r-1".into(),
    //     envelope: util::ErrorEnvelope { code: 6002, message: "上游异常".into(), detail: None, trace_id: "t-1".into() },
    // };
    // let j = serde_json::to_value(&err).unwrap_or_default();
    // assert_eq!(j["type"], "run_error");
    // assert_eq!(j["envelope"]["traceId"], "t-1");
}

#[test]
fn session_dto_roundtrips_camel_case() {
    let dto = SessionDto {
        id: "s-1".into(),
        title: "会话一".into(),
        model_id: Some("m-1".into()),
        settings: Some(SessionSettings {
            model_id: Some("m-2".into()),
            thinking_level: Some("high".into()),
            approval_policy: None,
            sandbox_mode: None,
        }),
        source: 1,
        fork_session_id: None,
        fork_ordinal: None,
        last_active_at: "2026-11-22T00:00:00Z".into(),
        created_at: "2026-11-22T00:00:00Z".into(),
        archived_at: None,
    };
    let json = serde_json::to_value(&dto).unwrap_or_default();
    assert_eq!(json["modelId"], "m-1");
    assert_eq!(
        json["settings"]["modelId"], "m-2",
        "settings 为结构化 SessionSettings 而非裸 JSON"
    );
    assert_eq!(json["settings"]["thinkingLevel"], "high");
    assert_eq!(json["lastActiveAt"], "2026-11-22T00:00:00Z");
    // brief 原文为 unwrap_or_default，但 SessionDto 未派生 Default；改用等价断言形态
    let back: SessionDto =
        serde_json::from_value(json).unwrap_or_else(|_| panic!("SessionDto 反序列化失败"));
    assert_eq!(back.id, "s-1");
    assert_eq!(
        back.settings.and_then(|s| s.thinking_level).as_deref(),
        Some("high")
    );
}

#[test]
fn run_request_parses_messages_attachments_and_override() {
    let raw = serde_json::json!({
        "messages": [{ "role": "user", "text": "你好" }],
        "attachments": ["u-1", "u-2"],
        "modelOverride": "m-9"
    });
    let req: RunRequest = serde_json::from_value(raw).unwrap_or_default();
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].text, "你好");
    assert_eq!(req.attachments.len(), 2);
    assert_eq!(req.model_override.as_deref(), Some("m-9"));
}

#[test]
fn auth_model_mcp_upload_dtos_shape() {
    let login = LoginRequest {
        username: "alice".into(),
        password: "pw".into(),
    };
    assert_eq!(
        serde_json::to_value(&login).unwrap_or_default()["username"],
        "alice"
    );
    let pair = TokenPair {
        access_token: "a".into(),
        refresh_token: "r".into(),
        token_type: "Bearer".into(),
        expires_in: 900,
    };
    assert_eq!(
        serde_json::to_value(&pair).unwrap_or_default()["accessToken"],
        "a"
    );
    let model = ModelDto {
        id: "m-1".into(),
        provider_id: "p-1".into(),
        model_key: "gpt-test".into(),
        display_name: "测试模型".into(),
        capabilities: ModelCapabilities {
            context_window: 128000,
            thinking: true,
            vision: false,
            max_output: 8192,
        },
        is_default: true,
    };
    let j = serde_json::to_value(&model).unwrap_or_default();
    assert_eq!(j["capabilities"]["contextWindow"], 128000);
    let mcp = McpServerDto {
        id: "x-1".into(),
        slug: "fs".into(),
        transport: 1,
        command: Some("npx".into()),
        args: vec!["-y".into()],
        env_mask: vec!["TOKEN=***".into()],
        base_url: None,
        headers_mask: vec![],
        enabled: true,
    };
    assert_eq!(
        serde_json::to_value(&mcp).unwrap_or_default()["envMask"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let ack = UploadAck {
        id: "u-1".into(),
        kind: 1,
        mime: "image/png".into(),
        size: 2048,
        digest: "d".into(),
    };
    assert_eq!(ack.kind, 1);
    let health = CapabilityReport {
        status: "ok".into(),
        version: "0.1.0".into(),
        capabilities: vec!["agent".into(), "auth".into()],
    };
    assert_eq!(
        serde_json::to_value(&health).unwrap_or_default()["capabilities"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}
