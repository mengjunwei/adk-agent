//! 插件管理端点集成测试（QA-DEF-P3-PLUGIN 批 1 骨架）：upload→list→detail→
//! status→delete 全链 + 门控。tar.gz 构造：tar+flate2 直组最小合法插件包
//! （plugin.json manifest=Agent Plugins v1 形态）。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

use http_api::test_support::sign_access_token as signed_access_token;

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: axum::body::Bytes,
    content_type: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    let req = req
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// 最小合法插件包 tar.gz：plugin.json（Agent Plugins v1 schema 形态）。
fn make_plugin_tar_gz(name: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "$schema": "https://agent-plugins.org/schemas/plugin.json",
        "name": name,
        "version": "1.0.0",
        "description": "测试插件"
    });
    let mut buf = Vec::new();
    {
        let enc = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::fast());
        let mut tar = tar::Builder::new(enc);
        let data = serde_json::to_vec(&manifest).unwrap_or_default();
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "plugin.json", data.as_slice())
            .unwrap_or_else(|e| panic!("tar append 失败: {e}"));
        tar.into_inner()
            .unwrap_or_else(|e| panic!("tar finish 失败: {e}"))
            .finish()
            .unwrap_or_else(|e| panic!("gz finish 失败: {e}"));
    }
    buf
}

fn multipart_body(boundary: &str, tar_gz: &[u8]) -> axum::body::Bytes {
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"plugin.tar.gz\"\r\ncontent-type: application/gzip\r\n\r\n").as_bytes());
    body.extend_from_slice(tar_gz);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    axum::body::Bytes::from(body)
}

#[tokio::test]
async fn plugin_upload_list_detail_status_delete_full_chain() {
    let (st, _tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let user = tester_user_id(st.db.conn()).await;
    let token = signed_access_token(user);
    let tar_gz = make_plugin_tar_gz("w13-plugin");
    let boundary = "w13boundary";

    // ① upload
    let (status, body) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/plugins/upload"),
        Some(&token),
        multipart_body(boundary, &tar_gz),
        Some(&format!("multipart/form-data; boundary={boundary}")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "upload 200：{body}");
    let pid = body["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(!pid.is_empty(), "回执带插件 id：{body}");
    assert_eq!(
        body["data"]["skillsCount"], 0,
        "无 skills 目录计数 0：{body}"
    );
    assert_eq!(body["data"]["hasMcp"], false, "无 mcp.json：{body}");

    // ② list 含该插件
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/plugins"),
        Some(&token),
        axum::body::Bytes::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["data"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|r| r["id"].as_str() == Some(pid.as_str())),
        "列表含新插件：{body}"
    );

    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/teams/{team}/plugins/{pid}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造 detail 请求失败: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let dstatus = resp.status();
    let dbody = axum::body::to_bytes(resp.into_body(), 65536)
        .await
        .unwrap_or_default();
    let (status, body) = (
        dstatus,
        serde_json::from_slice(&dbody).unwrap_or(serde_json::Value::Null),
    );
    assert_eq!(status, StatusCode::OK, "详情 200：{body}");
    assert_eq!(
        body["data"]["sourceFormat"], "agent-plugins",
        "来源格式：{body}"
    );

    // ④ status 停用→启停回读
    let (status, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/teams/{team}/plugins/{pid}"),
        Some(&token),
        axum::body::Bytes::from(br#"{"enabled":false}"#.to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "停用 200");
    let (_status, body) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/plugins/{pid}"),
        Some(&token),
        axum::body::Bytes::new(),
        None,
    )
    .await;
    assert_eq!(body["data"]["status"], 0, "停用态回读：{body}");

    // ⑤ delete
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/teams/{team}/plugins/{pid}"),
        Some(&token),
        axum::body::Bytes::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除 200：{body}");
    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/plugins/{pid}"),
        Some(&token),
        axum::body::Bytes::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "删除后详情 404");
}

async fn tester_user_id(conn: &sea_orm::DatabaseConnection) -> Uuid {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(conn)
        .await
        .unwrap_or_else(|e| panic!("查 tester 失败: {e}"))
        .unwrap_or_else(|| panic!("tester 应存在"))
        .id
}
