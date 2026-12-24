//! 会话 settings PATCH 写侧归一/枚举校验与 effective* 回显回归（①-D2 / ①-D4 / thinking 键齐平）。
//!
//! 锁死口径：
//! - 旧 snake_case `approval_policy` / `thinking_level` PATCH 迁移为 camelCase 落库回显，不残留旧键；
//! - `approvalPolicy` / `thinkingLevel: null` = 恢复默认（清除显式键，不穿透旧 snake 残留）；
//! - `approvalPolicy` / `thinkingLevel`（含 snake `thinking_level`）非法值或类型写侧返回
//!   HTTP 400 + code 1001（INVALID_PARAM）且原子不入库；
//! - `thinkingLevel` 合法五档 default/off/low/medium/high 写读回显与运行时 ThinkingPlan 同源：
//!   显式 `default` 回显 `"default"` 且计划为 `ThinkingPlan::Default`（模型默认不带参）；
//! - 读侧 `effective*` 与显式值分离、存量异常值回默认 `medium`。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;

use http_api::test_support::sign_access_token;

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(uri);
    req = req.header("authorization", format!("Bearer {token}"));
    let req = req
        .header("content-type", "application/json")
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_else(|e| panic!("读体失败: {e}"));
    let json = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}))
    };
    (status, json)
}

#[tokio::test]
async fn patch_settings_normalizes_keys_null_reset_and_validates_enums() {
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = sign_access_token(org.admin_user);
    let project = db_entities::fixtures::seed_project(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let provider = db_entities::fixtures::seed_provider(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/sessions", org.team),
        &token,
        Some(serde_json::json!({
            "title": "策略写侧回归",
            "projectId": project,
            "providerId": provider
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话 200：{body}");
    let sid = body["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("会话 id 缺失：{body}"))
        .to_string();
    let url = format!("/api/sessions/{sid}");

    // 1. 旧 snake_case 写入 auto_approve → 归一成 camelCase，回显一致
    let (st, b) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"approval_policy": "auto_approve"}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "snake PATCH 200：{b}");
    assert_eq!(
        b["data"]["effectiveApprovalPolicy"], "auto_approve",
        "回显=auto_approve：{b}"
    );
    assert_eq!(b["data"]["settings"]["approvalPolicy"], "auto_approve");
    assert!(b["data"]["settings"].get("approval_policy").is_none());

    // 2. camelCase 覆盖 + camel null 恢复默认 → 不穿透到残留 snake 键
    let (st, _) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"approval_policy": "auto_approve", "approvalPolicy": "always_confirm"}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, b) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"approvalPolicy": null}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        b["data"]["effectiveApprovalPolicy"], "ask_when_needed",
        "null 恢复默认且不得穿透 auto_approve：{b}"
    );
    assert_eq!(
        b["data"]["settings"]["approvalPolicy"],
        serde_json::Value::Null
    );

    // 3. 非法枚举 / 非法类型 / thinkingLevel 非法 → 400 InvalidInput(code=1000)，GET 复读未变
    for bad_settings in [
        serde_json::json!({"approvalPolicy": "bogus_policy"}),
        serde_json::json!({"approval_policy": "auto_approve_typo"}),
        serde_json::json!({"approvalPolicy": 123}),
        serde_json::json!({"thinkingLevel": "turbo"}),
    ] {
        let (st, b) = send(
            &app,
            Method::PATCH,
            &url,
            &token,
            Some(serde_json::json!({"settings": bad_settings})),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "非法值须 HTTP 400：{bad_settings} {b}"
        );
        assert_eq!(
            b["code"],
            util::ErrorCode::INVALID_PARAM,
            "InvalidInput 错误码 1001：{b}"
        );
    }
    let (st, b) = send(&app, Method::GET, &url, &token, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["effectiveApprovalPolicy"], "ask_when_needed");
    assert_eq!(b["data"]["effectiveThinkingLevel"], "medium");

    // 合法 thinkingLevel 正常写入；null 清除显式覆盖回 medium（不动 thinking 透传链）
    let (st, b) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"thinkingLevel": "high"}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["effectiveThinkingLevel"], "high");
    let (st, b) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"thinkingLevel": null}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["effectiveThinkingLevel"], "medium");
}

#[tokio::test]
async fn thinking_level_key_parity_write_echo_and_runtime_plan() {
    use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};

    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = sign_access_token(org.admin_user);
    let project = db_entities::fixtures::seed_project(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let provider = db_entities::fixtures::seed_provider(
        org.state.db.conn(),
        org.tenant,
        org.team,
        org.admin_user,
    )
    .await;
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{}/sessions", org.team),
        &token,
        Some(serde_json::json!({
            "title": "thinking 键齐平回归",
            "projectId": project,
            "providerId": provider
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话 200：{body}");
    let sid = body["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("会话 id 缺失：{body}"))
        .to_string();
    let url = format!("/api/sessions/{sid}");

    // 1. 5 个合法档（含 default）分别经 camel / snake 写入：落库只留 camel，回显与运行时计划同源一致
    let expected = [
        ("default", llm::ThinkingPlan::Default),
        ("off", llm::ThinkingPlan::Off),
        ("low", llm::ThinkingPlan::Level(adk_core::Effort::Low)),
        ("medium", llm::ThinkingPlan::Level(adk_core::Effort::Medium)),
        ("high", llm::ThinkingPlan::Level(adk_core::Effort::High)),
    ];
    for (level, plan) in expected {
        for key in ["thinkingLevel", "thinking_level"] {
            let (st, b) = send(
                &app,
                Method::PATCH,
                &url,
                &token,
                Some(serde_json::json!({"settings": {key: level}})),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{key}={level} 应 200：{b}");
            assert_eq!(
                b["data"]["effectiveThinkingLevel"], level,
                "回显须={level}：{b}"
            );
            assert_eq!(b["data"]["settings"]["thinkingLevel"], level);
            assert!(b["data"]["settings"].get("thinking_level").is_none());
            let stored = b["data"]["settings"].clone();
            assert_eq!(
                agent::thinking::thinking_plan_from_settings(Some(&stored)),
                plan,
                "运行计划与回显同源：{level}"
            );
            assert_eq!(
                agent::thinking::settings_thinking_level(Some(&stored)),
                b["data"]["effectiveThinkingLevel"],
            );
        }
    }

    // 2. 存量脏 snake 键 + camel null → 删双键不穿透 snake，回显回既有默认 medium，运行计划 Default
    let session_uuid = uuid::Uuid::parse_str(&sid).unwrap_or_else(|e| panic!("uuid 解析: {e}"));
    let row = db_entities::sessions::Entity::find_by_id(session_uuid)
        .one(org.state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"))
        .unwrap_or_else(|| panic!("会话不存在"));
    let mut am = row.into_active_model();
    am.settings = Set(Some(serde_json::json!({
        "thinking_level": "high",
        "providerId": provider.to_string()
    })));
    am.update(org.state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("注入存量 snake 键: {e}"));

    let (st, b) = send(
        &app,
        Method::PATCH,
        &url,
        &token,
        Some(serde_json::json!({"settings": {"thinkingLevel": null}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "camel null 200：{b}");
    assert!(b["data"]["settings"].get("thinking_level").is_none());
    assert!(b["data"]["settings"]["thinkingLevel"].is_null());
    assert_eq!(
        b["data"]["effectiveThinkingLevel"], "medium",
        "null 恢复既有默认 medium 且不穿透 snake high：{b}"
    );
    assert_eq!(
        agent::thinking::thinking_plan_from_settings(Some(&b["data"]["settings"])),
        llm::ThinkingPlan::Default
    );

    // 3. 非法枚举与非法类型（camel + snake）→ HTTP 400 code=1001，GET 复读完全未变
    let (_, baseline_body) = send(&app, Method::GET, &url, &token, None).await;
    let baseline_settings = baseline_body["data"]["settings"].clone();
    for bad_settings in [
        serde_json::json!({"thinkingLevel": "garbage_123"}),
        serde_json::json!({"thinking_level": "garbage_123"}),
        serde_json::json!({"thinkingLevel": 123}),
        serde_json::json!({"thinking_level": 123}),
        serde_json::json!({"thinkingLevel": true}),
        serde_json::json!({"thinking_level": {"x": 1}}),
        serde_json::json!({"thinking_level": ["high"]}),
    ] {
        let (st, b) = send(
            &app,
            Method::PATCH,
            &url,
            &token,
            Some(serde_json::json!({"settings": bad_settings})),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "非法 thinking 写须 HTTP 400：{bad_settings} {b}"
        );
        assert_eq!(b["code"], util::ErrorCode::INVALID_PARAM, "code 1001：{b}");
        let (gst, gb) = send(&app, Method::GET, &url, &token, None).await;
        assert_eq!(gst, StatusCode::OK);
        assert_eq!(
            gb["data"]["effectiveThinkingLevel"], "medium",
            "拒绝后回显不变"
        );
        assert_eq!(
            gb["data"]["settings"], baseline_settings,
            "拒绝后原子不入库：{bad_settings}"
        );
    }
}
