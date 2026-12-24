//! 会话 settings PATCH 写侧归一/枚举校验与 effective* 回显回归（①-D2 / ①-D4）。
//!
//! 锁死口径：
//! - 旧 snake_case `approval_policy` PATCH 迁移为 camelCase `approvalPolicy` 落库回显，不残留旧键；
//! - `approvalPolicy: null` = 恢复默认 `ask_when_needed`（清除显式键，不穿透旧 snake 残留）；
//! - `approvalPolicy` / `thinkingLevel` 非法值写侧返回 HTTP 400 + code 1001（INVALID_PARAM）且不入库；
//! - 读侧 `effective*` 与显式值分离、存量异常值回默认。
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
