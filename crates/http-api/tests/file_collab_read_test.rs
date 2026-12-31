//! item 282 G6 协作者读（GET /api/files/{id} 授权扩展）端到端行为测试：
//! 属主/平台管理员直读不回归；同会话协作者（`SessionCtx::can_read` 单源）放行；
//! 非同会话用户（含同团队成员 / 仅另一会话的授权者）仍 403；孤儿附件（无会话
//! 归属）维持 403；伪造 text 标记行不构成归属（放行判据 = session_events codec
//! 行 meta InlineData 可信锚）。
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

use http_api::test_support::minimal_org;

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default()
        .to_vec();
    (status, headers, bytes)
}

fn json_req(method: Method, url: &str, token: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(url)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

fn get_req(url: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(url)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
}

/// multipart 上传 PNG（二进制安全直拼——from_utf8_lossy 会破坏 PNG magic），
/// 返回 UploadAck.id。
async fn upload_png(app: &axum::Router, token: &str, team: Uuid, png: &[u8]) -> String {
    let boundary = "----adkg6";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"shot.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = Request::post(format!("/api/teams/{team}/uploads"))
        .header("authorization", format!("Bearer {token}"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let (status, _, bytes) = send(app, req).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "上传应成功: {}",
        String::from_utf8_lossy(&bytes)
    );
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    json["data"]["id"].as_str().unwrap_or_default().to_string()
}

async fn create_session(
    app: &axum::Router,
    token: &str,
    team: Uuid,
    project: Uuid,
    provider: Uuid,
    title: &str,
) -> Uuid {
    let (status, _, bytes) = send(
        app,
        json_req(
            Method::POST,
            &format!("/api/teams/{team}/sessions"),
            token,
            serde_json::json!({ "title": title, "projectId": project, "providerId": provider }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "建会话 200: {}",
        String::from_utf8_lossy(&bytes)
    );
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    Uuid::parse_str(json["data"]["id"].as_str().unwrap_or_default())
        .unwrap_or_else(|e| panic!("会话 id 解析失败: {e}"))
}

/// 属主写会话授权行（PUT grants）。
async fn put_grants(
    app: &axum::Router,
    owner_token: &str,
    team: Uuid,
    sid: Uuid,
    grants: serde_json::Value,
) {
    let (status, _, bytes) = send(
        app,
        json_req(
            Method::PUT,
            &format!("/api/teams/{team}/resources/session/{sid}/grants"),
            owner_token,
            serde_json::json!({ "grants": grants }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "写 grants 200: {}",
        String::from_utf8_lossy(&bytes)
    );
}

/// 写一行 USER MESSAGE codec 行（经真实 transcript.append 落库）：`anchored=true`
/// 带 executor 期B B2 注锚形态（meta.parts InlineData annotations.fileId）；
/// `anchored=false` 只有 text 里的 `[附件 file …]` 标记行、无 meta 锚（伪造面）。
async fn seed_user_message_row(
    state: &http_api::state::AppState,
    session_id: Uuid,
    file_id: &str,
    anchored: bool,
) {
    let meta = if anchored {
        serde_json::json!({ "parts": [{
            "mime_type": "image/png",
            "data": [],
            "uri": format!("adk-attachment://{file_id}"),
            "annotations": { "fileId": file_id, "mime": "image/png", "size": 4 }
        }] })
    } else {
        serde_json::json!({ "parts": [] })
    };
    let mut events = vec![transcript::NewSessionEvent {
        kind: transcript::EventKind::MESSAGE,
        role: Some(transcript::EventRole::USER),
        agent_path: String::new(),
        text: Some(format!("[附件 file {file_id}: image/png]")),
        content_ref: None,
        content_digest: None,
        meta: Some(meta),
        input_tokens: None,
        output_tokens: None,
    }];
    state
        .transcript
        .append(session_id, &mut events)
        .await
        .unwrap_or_else(|e| panic!("写会话事件失败: {e}"));
}

/// 协作者读授权矩阵：属主/平台管理员/同会话 viewer/团队 manage_any 放行；
/// 无关系同团队成员 / 仅另一会话授权者 403；会话绑定产物（session_id 直取）
/// 同边界。
#[tokio::test]
async fn session_collaborator_read_matrix() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g6-alice").await;
    let bob = org.add_account("g6-bob").await;
    let carol = org.add_account("g6-carol").await;
    let dave = org.add_account("g6-dave").await;
    for u in [alice, bob, carol] {
        org.add_team_member(u, "team_member").await;
    }
    org.add_team_member(dave, "team_admin").await;
    let alice_token = org.login("g6-alice").await;
    let bob_token = org.login("g6-bob").await;
    let carol_token = org.login("g6-carol").await;
    let dave_token = org.login("g6-dave").await;
    let admin_token = http_api::test_support::sign_access_token(org.admin_user);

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
    let sid = create_session(&app, &alice_token, org.team, project, provider, "G6 会话").await;
    let sid2 = create_session(&app, &alice_token, org.team, project, provider, "G6 他会话").await;
    // bob = 本会话 viewer（同会话协作者）；carol = 仅另一会话 viewer（非同会话）
    put_grants(
        &app,
        &alice_token,
        org.team,
        sid,
        serde_json::json!([{ "userId": bob.to_string(), "relation": "viewer" }]),
    )
    .await;
    put_grants(
        &app,
        &alice_token,
        org.team,
        sid2,
        serde_json::json!([{ "userId": carol.to_string(), "relation": "viewer" }]),
    )
    .await;

    let png = b"\x89PNG\r\n\x1a\ng6-matrix".to_vec();
    let fid = upload_png(&app, &alice_token, org.team, &png).await;
    assert!(!fid.is_empty(), "UploadAck.id 非空");
    seed_user_message_row(&org.state, sid, &fid, true).await;
    let file_url = format!("/api/files/{fid}");

    // 属主直读（不回归）
    let (status, headers, bytes) = send(&app, get_req(&file_url, &alice_token)).await;
    assert_eq!(status, StatusCode::OK, "属主读自己的文件 200");
    assert_eq!(bytes, png, "属主读回字节一致");
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "image/png"
    );
    // 平台管理员直读（不回归）
    let (status, _, bytes) = send(&app, get_req(&file_url, &admin_token)).await;
    assert_eq!(status, StatusCode::OK, "平台管理员读 200");
    assert_eq!(bytes, png, "平台管理员字节一致");
    // 同会话 viewer 协作者（SessionCtx::can_read 单源）放行
    let (status, _, bytes) = send(&app, get_req(&file_url, &bob_token)).await;
    assert_eq!(status, StatusCode::OK, "同会话 viewer 协作者读 200");
    assert_eq!(bytes, png, "协作者读回字节一致");
    // 团队 manage_any（非属主，can_read Admin 关系）放行
    let (status, _, bytes) = send(&app, get_req(&file_url, &dave_token)).await;
    assert_eq!(status, StatusCode::OK, "manage_any 可读者读 200");
    assert_eq!(bytes, png, "manage_any 字节一致");
    // 同团队成员无会话关系 → 403
    let (status, _, _) = send(&app, get_req(&file_url, &carol_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "同团队成员无本会话关系 403");
    // 仅另一会话 viewer（非同会话用户）→ 403
    assert_ne!(sid, sid2);
    let (status, _, _) = send(&app, get_req(&format!("/api/files/{fid}"), &carol_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "非同会话授权者仍 403");

    // 会话绑定产物（session_id 直取：工具产物 store_edited / 工作区抄送形态）
    let artifacts = org
        .state
        .artifacts
        .clone()
        .unwrap_or_else(|| panic!("夹具应装配 artifacts"));
    let png2 = b"\x89PNG\r\n\x1a\ng6-bound".to_vec();
    let ack = artifacts
        .store(
            org.tenant,
            alice,
            Some(sid),
            "vision-crop.png",
            png2.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("会话绑定产物入库失败: {e}"));
    let bound_url = format!("/api/files/{}", ack.id);
    let (status, _, bytes) = send(&app, get_req(&bound_url, &bob_token)).await;
    assert_eq!(status, StatusCode::OK, "会话绑定产物：同会话 viewer 200");
    assert_eq!(bytes, png2, "会话绑定产物字节一致");
    let (status, _, _) = send(&app, get_req(&bound_url, &carol_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "会话绑定产物：非同会话 403");
    let (status, _, _) = send(&app, get_req(&bound_url, &alice_token)).await;
    assert_eq!(status, StatusCode::OK, "会话绑定产物：属主 200");
}

/// 孤儿附件与伪造文本防线：无会话归属的孤儿上传维持属主/管理员（协作者 403）；
/// 用户可自写 `[附件 file …]` 标记行但不带 meta 可信锚 → 不构成归属；未注锚的
/// 会话内文本引用亦不放行。
#[tokio::test]
async fn orphan_and_spoofed_text_attachment_stay_denied() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g6o-alice").await;
    let bob = org.add_account("g6o-bob").await;
    let carol = org.add_account("g6o-carol").await;
    for u in [alice, bob, carol] {
        org.add_team_member(u, "team_member").await;
    }
    let alice_token = org.login("g6o-alice").await;
    let bob_token = org.login("g6o-bob").await;
    let carol_token = org.login("g6o-carol").await;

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
    let sid = create_session(
        &app,
        &alice_token,
        org.team,
        project,
        provider,
        "G6 孤儿会话",
    )
    .await;
    put_grants(
        &app,
        &alice_token,
        org.team,
        sid,
        serde_json::json!([{ "userId": bob.to_string(), "relation": "viewer" }]),
    )
    .await;

    // 孤儿上传：无任何会话引用（session_id NULL + 无锚）
    let png = b"\x89PNG\r\n\x1a\ng6-orphan".to_vec();
    let orphan = upload_png(&app, &alice_token, org.team, &png).await;
    let orphan_url = format!("/api/files/{orphan}");
    let (status, _, bytes) = send(&app, get_req(&orphan_url, &alice_token)).await;
    assert_eq!(status, StatusCode::OK, "孤儿附件属主仍可读");
    assert_eq!(bytes, png);
    let (status, _, _) = send(&app, get_req(&orphan_url, &bob_token)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "孤儿附件协作者维持 403（无会话归属）"
    );
    let admin_token = http_api::test_support::sign_access_token(org.admin_user);
    let (status, _, _) = send(&app, get_req(&orphan_url, &admin_token)).await;
    assert_eq!(status, StatusCode::OK, "孤儿附件平台管理员可读");

    // 伪造面 ①：carol 自建会话并写含 `[附件 file {orphan}: image/png]` 文本的
    // 用户消息（无 meta 锚）——即便 carol 是该会话属主（可读），也不得据此读他人孤儿
    let carol_sid = create_session(
        &app,
        &carol_token,
        org.team,
        project,
        provider,
        "G6 伪造会话",
    )
    .await;
    seed_user_message_row(&org.state, carol_sid, &orphan, false).await;
    let (status, _, _) = send(&app, get_req(&orphan_url, &carol_token)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "伪造文本标记行不构成归属（无 meta 锚 → 403）"
    );

    // 伪造面 ②：属主会话内只有未注锚的文本引用（无 meta 锚）→ 协作者同样 403
    let png2 = b"\x89PNG\r\n\x1a\ng6-unanchored".to_vec();
    let unanchored = upload_png(&app, &alice_token, org.team, &png2).await;
    seed_user_message_row(&org.state, sid, &unanchored, false).await;
    let (status, _, _) = send(
        &app,
        get_req(&format!("/api/files/{unanchored}"), &bob_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "未注锚的会话内文本引用不放行（403）"
    );
}
