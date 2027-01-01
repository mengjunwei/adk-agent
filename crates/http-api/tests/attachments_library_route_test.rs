//! item 316 G7 附件/产物库端点端到端测试（T-3 / B-6 S1 + B-7 S2 + G2 协作者读增量）。
//!
//! 覆盖面：
//! 1. S1 三臂（本人 / 绑定 / 锚候选）与**不变式「列表 ⊆ 可下载」**（返回每行
//!    `GET /api/files/{id}` 200）；负例（非协作者 / 普通团队成员对团队可见会话 /
//!    伪造标记行 / 绑定不可读会话但锚在可读会话不列且 GET 403 / 平台管理员非成员
//!    无列表旁路 / 跨租户锚 / 死租户 / 孤儿）。
//! 2. `R(me)` ≡ `load_session_ctx.can_read` 镜像：owner / grant viewer / manage_any
//!    团队管理员 / 租户创建者非成员臂 / archived 团队 / 死租户。
//! 3. S1 过滤（kind/origin/session_id/q/scope）、复合游标分页、非法参数 1001。
//! 4. S2 会话附件（属主 / 协作者含非图 + STEER / 非成员 403 / 幽灵 404 / 死租户
//!    404 / 伪造标记行不列）与 DTO 防探测（sessionId 仅可读会话填充、无
//!    objectKey/URL/total）。
//!
//! 风格约束：测试体内禁 unwrap()/expect()——错误一律 unwrap_or_else(|e| panic!("...: {e}")) 透出。
use std::collections::HashSet;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use tower::ServiceExt;
use uuid::Uuid;

use http_api::state::AppState;
use http_api::test_support::{TestOrg, minimal_org, sign_access_token};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ng7-route-png";
const PDF: &[u8] = b"%PDF-1.7\ng7-route-pdf\n%%EOF\n";

// ---------------------------------------------------------------------------
// HTTP / DB 夹具
// ---------------------------------------------------------------------------

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"));
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 << 20)
        .await
        .unwrap_or_default()
        .to_vec();
    (status, headers, bytes)
}

fn get_req(url: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(url)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"))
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

async fn get_json(app: &axum::Router, url: &str, token: &str) -> (StatusCode, serde_json::Value) {
    let (status, _, bytes) = send(app, get_req(url, token)).await;
    let json = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}))
    };
    (status, json)
}

async fn get_status(app: &axum::Router, url: &str, token: &str) -> StatusCode {
    let (status, _, _) = send(app, get_req(url, token)).await;
    status
}

/// GET /api/attachments?<query>（成功断言 200，返回 data）。
async fn list_ok(app: &axum::Router, token: &str, query: &str) -> serde_json::Value {
    let url = if query.is_empty() {
        "/api/attachments".to_string()
    } else {
        format!("/api/attachments?{query}")
    };
    let (status, json) = get_json(app, &url, token).await;
    assert_eq!(status, StatusCode::OK, "S1 列表应 200: {url} -> {json}");
    assert_eq!(json["code"], 0, "信封 code=0：{json}");
    json["data"].clone()
}

fn items_of(data: &serde_json::Value) -> Vec<serde_json::Value> {
    data["items"].as_array().cloned().unwrap_or_default()
}

fn id_set(data: &serde_json::Value) -> HashSet<String> {
    items_of(data)
        .iter()
        .map(|it| it["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn set_of(ids: &[String]) -> HashSet<String> {
    ids.iter().cloned().collect()
}

/// 单元素集合（避免 `&[x.clone()]` 触发 clippy::cloned_ref_to_slice_refs）。
fn one(id: &str) -> HashSet<String> {
    let mut s = HashSet::new();
    s.insert(id.to_string());
    s
}

fn item_of<'a>(items: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    items
        .iter()
        .find(|it| it["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("列表应含 {id}: {items:?}"))
}

/// multipart 上传（任意字节，二进制安全直拼）→ (status, envelope json)。
async fn upload_raw(
    app: &axum::Router,
    token: &str,
    team: Uuid,
    filename: &str,
    bytes: &[u8],
) -> (StatusCode, serde_json::Value) {
    let boundary = "----adkg7";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = Request::post(format!("/api/teams/{team}/uploads"))
        .header("authorization", format!("Bearer {token}"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("构造上传请求失败: {e}"));
    let (status, _, resp_bytes) = send(app, req).await;
    let json = serde_json::from_slice(&resp_bytes).unwrap_or(serde_json::json!({}));
    (status, json)
}

async fn upload_ok(
    app: &axum::Router,
    token: &str,
    team: Uuid,
    filename: &str,
    bytes: &[u8],
) -> String {
    let (status, json) = upload_raw(app, token, team, filename, bytes).await;
    assert_eq!(status, StatusCode::OK, "上传应成功 {filename}: {json}");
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

/// 追加一条会话事件行（经真实 transcript.append 落库；tenant 随会话行带入）。
async fn append_event(
    state: &AppState,
    session_id: Uuid,
    kind: i16,
    role: i16,
    text: String,
    meta: serde_json::Value,
) {
    let mut events = vec![transcript::NewSessionEvent {
        kind,
        role: Some(role),
        agent_path: String::new(),
        text: Some(text),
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

fn note_line(file_id: &str, mime: &str) -> String {
    format!("[附件 file {file_id}: {mime}]")
}

/// executor 注锚形态（executor apply_attachment_anchor 产物）：image 带 uri +
/// adkVision；非图无 uri 无 adkVision。
fn anchor_meta(file_id: &str, mime: &str) -> serde_json::Value {
    let mut part = serde_json::Map::new();
    part.insert("mime_type".into(), serde_json::json!(mime));
    part.insert("data".into(), serde_json::json!("JVBERi0="));
    if mime.starts_with("image/") {
        part.insert(
            "uri".into(),
            serde_json::json!(format!("adk-attachment://{file_id}")),
        );
    }
    let mut ann = serde_json::Map::new();
    ann.insert("fileId".into(), serde_json::json!(file_id));
    ann.insert("mime".into(), serde_json::json!(mime));
    ann.insert("size".into(), serde_json::json!(4));
    ann.insert("digest".into(), serde_json::json!("00"));
    if mime.starts_with("image/") {
        ann.insert(
            "adkVision".into(),
            serde_json::json!({ "digest": "sha256:00", "release": null }),
        );
    }
    part.insert("annotations".into(), serde_json::Value::Object(ann));
    serde_json::json!({ "parts": [serde_json::Value::Object(part)] })
}

#[allow(clippy::too_many_arguments)] // 夹具透传 store_with_origin 全参（测试辅助）
async fn store_bound(
    state: &AppState,
    origin: i16,
    team_id: Option<Uuid>,
    tenant: Uuid,
    owner: Uuid,
    session: Option<Uuid>,
    filename: &str,
    bytes: &[u8],
) -> String {
    let svc = state
        .artifacts
        .clone()
        .unwrap_or_else(|| panic!("夹具应装配 artifacts"));
    let ack = svc
        .store_with_origin(
            origin,
            team_id,
            tenant,
            owner,
            session,
            filename,
            bytes.to_vec(),
        )
        .await
        .unwrap_or_else(|e| panic!("store_with_origin 失败: {e}"));
    ack.id
}

async fn set_platform_admin(state: &AppState, user: Uuid) {
    let row = db_entities::users::Entity::find_by_id(user)
        .one(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查用户失败: {e}"))
        .unwrap_or_else(|| panic!("用户应存在"));
    let mut am = row.into_active_model();
    am.is_platform_admin = Set(true);
    am.update(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("置平台管理员失败: {e}"));
}

async fn set_session_visibility(state: &AppState, sid: Uuid, visibility: i16) {
    let row = db_entities::sessions::Entity::find_by_id(sid)
        .one(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话失败: {e}"))
        .unwrap_or_else(|| panic!("会话应存在"));
    let mut am = row.into_active_model();
    am.visibility = Set(visibility);
    am.update(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("改会话可见性失败: {e}"));
}

async fn seed_project(state: &AppState, tenant: Uuid, team: Uuid, actor: Uuid) -> Uuid {
    db_entities::fixtures::seed_project(state.db.conn(), tenant, team, actor).await
}

async fn seed_provider(state: &AppState, tenant: Uuid, team: Uuid, actor: Uuid) -> Uuid {
    db_entities::fixtures::seed_provider(state.db.conn(), tenant, team, actor).await
}

/// 平台 API 建租户（带首个管理员：建号 + created_by 锚 + 默认团队 + team_admin 成员行）。
async fn create_tenant(
    app: &axum::Router,
    state: &AppState,
    admin_token: &str,
    name: &str,
    username: &str,
    password: &str,
) -> (Uuid, Uuid, Uuid) {
    let (status, _, bytes) = send(
        app,
        json_req(
            Method::POST,
            "/api/platform/tenants",
            admin_token,
            serde_json::json!({
                "name": name,
                "adminUsername": username,
                "adminPassword": password,
            }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "建租户 200: {}",
        String::from_utf8_lossy(&bytes)
    );
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let tenant = Uuid::parse_str(json["data"]["id"].as_str().unwrap_or_default())
        .unwrap_or_else(|e| panic!("租户 id 解析失败: {e}"));
    let team = state
        .tenant_team
        .default_team_of(tenant)
        .await
        .unwrap_or_else(|e| panic!("默认团队缺失: {e}"));
    let user = state
        .auth
        .find_active_by_username(username)
        .await
        .unwrap_or_else(|e| panic!("查名失败: {e}"))
        .unwrap_or_else(|| panic!("租户管理员 {username} 应已建"));
    (tenant, team, user)
}

/// 直插团队成员行（指定团队 + 角色 code）。
async fn add_team_member_in(
    state: &AppState,
    tenant: Uuid,
    team: Uuid,
    user: Uuid,
    role_code: &str,
    actor: Uuid,
) {
    let role = db_entities::roles::Entity::find()
        .filter(db_entities::roles::Column::TenantId.eq(tenant))
        .filter(db_entities::roles::Column::Code.eq(role_code))
        .one(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查角色失败: {e}"))
        .unwrap_or_else(|| panic!("内置角色 {role_code} 应已播种"));
    db_entities::team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role_id: Set(role.id),
        created_by: Set(actor),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(state.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插团队成员失败: {e}"));
    state
        .authz
        .invalidate_user(user)
        .await
        .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
}

async fn remove_team_membership(state: &AppState, team: Uuid, user: Uuid) {
    db_entities::team_members::Entity::delete_many()
        .filter(db_entities::team_members::Column::TeamId.eq(team))
        .filter(db_entities::team_members::Column::UserId.eq(user))
        .exec(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("删团队成员行失败: {e}"));
    state
        .authz
        .invalidate_user(user)
        .await
        .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
}

async fn archive_team(state: &AppState, team: Uuid) {
    let row = db_entities::teams::Entity::find_by_id(team)
        .one(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查团队失败: {e}"))
        .unwrap_or_else(|| panic!("团队应存在"));
    let mut am = row.into_active_model();
    am.archived_at = Set(Some(chrono::Utc::now()));
    am.update(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("归档团队失败: {e}"));
    // 归档团队使团队作用域判定出界——失效相关用户缓存（测试内保守全量可接受：
    // invalidate_user 逐个调用）
    let members: Vec<Uuid> = db_entities::team_members::Entity::find()
        .filter(db_entities::team_members::Column::TeamId.eq(team))
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查团队成员失败: {e}"))
        .into_iter()
        .map(|m| m.user_id)
        .collect();
    for u in members {
        state
            .authz
            .invalidate_user(u)
            .await
            .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
    }
}

async fn token_of(org: &TestOrg, username: &str) -> String {
    org.login(username).await
}

/// 断言一条列表项不含越界字段（S-3：无 objectKey/URL/total）。
fn assert_no_leak_fields(item: &serde_json::Value) {
    let obj = item
        .as_object()
        .unwrap_or_else(|| panic!("列表项应为对象：{item}"));
    for forbidden in ["objectKey", "object_key", "url", "downloadUrl", "total"] {
        assert!(
            !obj.contains_key(forbidden),
            "AttachmentDto 不得含 {forbidden}：{item}"
        );
    }
}

// ---------------------------------------------------------------------------
// 1. S1 三臂 + 不变式 + 负例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s1_three_arms_invariant_and_negative_cases() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g7-alice").await;
    org.add_team_member(alice, "team_member").await;
    let bob = org.add_account("g7-bob").await;
    org.add_team_member(bob, "team_member").await;
    let carol = org.add_account("g7-carol").await;
    org.add_team_member(carol, "team_member").await;
    let dave = org.add_account("g7-dave").await;
    org.add_team_member(dave, "team_admin").await;
    // erin：S1 显式 editor grant（R 的 grant 臂含 viewer ∪ editor）
    let erin = org.add_account("g7-erin").await;
    org.add_team_member(erin, "team_member").await;
    let plat = org.add_account("g7-plat").await;
    set_platform_admin(&org.state, plat).await;
    let alice_token = token_of(&org, "g7-alice").await;
    let bob_token = token_of(&org, "g7-bob").await;
    let carol_token = token_of(&org, "g7-carol").await;
    let dave_token = token_of(&org, "g7-dave").await;
    let erin_token = token_of(&org, "g7-erin").await;
    let plat_token = sign_access_token(plat);

    let project = seed_project(&org.state, org.tenant, org.team, org.admin_user).await;
    let provider = seed_provider(&org.state, org.tenant, org.team, org.admin_user).await;
    let s1 = create_session(&app, &alice_token, org.team, project, provider, "G7 S1").await;
    let s2 = create_session(&app, &alice_token, org.team, project, provider, "G7 S2").await;
    // S1 置团队可见：锁定「团队可见 ≠ can_read」（load_session_ctx 无 visibility 分支）——
    // 普通团队成员 carol 仍不可读/不可列。
    set_session_visibility(&org.state, s1, db_entities::sessions::VISIBILITY_TEAM).await;
    put_grants(
        &app,
        &alice_token,
        org.team,
        s1,
        serde_json::json!([
            { "userId": bob.to_string(), "relation": "viewer" },
            { "userId": erin.to_string(), "relation": "editor" },
        ]),
    )
    .await;

    // a. 无锚上传（仅属主本人臂）
    let up_plain = upload_ok(&app, &alice_token, org.team, "My Shot.PNG", PNG).await;
    // b. 图片锚定 S1
    let up_img = upload_ok(&app, &alice_token, org.team, "anchor.png", PNG).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_img, "image/png"),
        anchor_meta(&up_img, "image/png"),
    )
    .await;
    // c. 非图（PDF）锚定 S1（G2：非图 InlineData 锚）
    let up_pdf = upload_ok(&app, &alice_token, org.team, "doc.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_pdf, "application/pdf"),
        anchor_meta(&up_pdf, "application/pdf"),
    )
    .await;
    // d. STEER PDF 锚定 S1（G2-b：STEER 行纳入扫描）
    let up_steer = upload_ok(&app, &alice_token, org.team, "steer.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::STEER,
        transcript::EventRole::USER,
        note_line(&up_steer, "application/pdf"),
        anchor_meta(&up_steer, "application/pdf"),
    )
    .await;
    // e/f. 绑定产物（S1 可读 / S2 仅属主可读）
    let bound_s1 = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        None,
        org.tenant,
        alice,
        Some(s1),
        "vision-crop-s1.png",
        PNG,
    )
    .await;
    let bound_s2 = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        None,
        org.tenant,
        alice,
        Some(s2),
        "vision-crop-s2.png",
        PNG,
    )
    .await;
    // g. 锚定 S2（bob 不可读，仅属主/团队管理员可见）
    let up_s2 = upload_ok(&app, &alice_token, org.team, "s2.png", PNG).await;
    append_event(
        &org.state,
        s2,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_s2, "image/png"),
        anchor_meta(&up_s2, "image/png"),
    )
    .await;
    // h. 伪造标记行靶：alice 的孤儿上传，bob 可写的 S1 里出现同形标记行（无 meta 锚）
    let up_forged = upload_ok(&app, &alice_token, org.team, "orphan-secret.png", PNG).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_forged, "image/png"),
        serde_json::json!({ "parts": [] }),
    )
    .await;

    // ---- alice（属主）：Arm O 全量 + Arm B 绑定（S1/S2 均可读） ----
    let alice_all = set_of(&[
        up_plain.clone(),
        up_img.clone(),
        up_pdf.clone(),
        up_steer.clone(),
        bound_s1.clone(),
        bound_s2.clone(),
        up_s2.clone(),
        up_forged.clone(),
    ]);
    let alice_data = list_ok(&app, &alice_token, "").await;
    let alice_items = items_of(&alice_data);
    assert_eq!(id_set(&alice_data), alice_all, "alice S1 = 全部 8 行");
    for it in &alice_items {
        assert_no_leak_fields(it);
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &alice_token).await,
            StatusCode::OK,
            "不变式：alice 列表行 {id} 必可下载"
        );
    }
    // 上传行 DTO 字段（B-3：origin=1、teamId=上传团队、display_name 保大小写）
    let plain_item = item_of(&alice_items, &up_plain);
    assert_eq!(
        plain_item["filename"], "My_Shot.PNG",
        "display_name sanitize 保大小写"
    );
    assert_eq!(plain_item["origin"], 1, "上传 origin=1");
    assert_eq!(plain_item["teamId"], org.team.to_string(), "上传写 team_id");
    assert_eq!(plain_item["kind"], 1);
    assert_eq!(plain_item["mime"], "image/png");
    assert!(plain_item["sessionId"].is_null(), "上传行未绑定会话");
    // 绑定产物：sessionId/sessionTitle 可读会话填充；teamId 回落绑定会话 team_id
    let bound_item = item_of(&alice_items, &bound_s1);
    assert_eq!(bound_item["sessionId"], s1.to_string());
    assert_eq!(bound_item["sessionTitle"], "G7 S1");
    assert_eq!(
        bound_item["teamId"],
        org.team.to_string(),
        "teamId 回落绑定会话团队"
    );
    assert_eq!(bound_item["origin"], 2, "vision 产物 origin=2");

    // ---- bob（S1 viewer）：Arm B 绑定 + Arm C 锚候选（图 + 非图 + STEER）；伪造不列 ----
    let bob_expect = set_of(&[
        bound_s1.clone(),
        up_img.clone(),
        up_pdf.clone(),
        up_steer.clone(),
    ]);
    let bob_data = list_ok(&app, &bob_token, "").await;
    assert_eq!(
        id_set(&bob_data),
        bob_expect,
        "bob S1 = 绑定 S1 + S1 锚候选"
    );
    let bob_items = items_of(&bob_data);
    for it in &bob_items {
        assert_no_leak_fields(it);
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &bob_token).await,
            StatusCode::OK,
            "不变式：bob 列表行 {id} 必可下载（200）"
        );
        assert_eq!(it["ownerUserId"], alice.to_string(), "协作者行 owner=alice");
    }
    // 锚候选行：contextSession* 填可读会话 S1；绑定 sessionId 仅可读会话填充
    let img_item = item_of(&bob_items, &up_img);
    assert_eq!(
        img_item["contextSessionId"],
        s1.to_string(),
        "contextSessionId 命中可读会话"
    );
    assert_eq!(img_item["contextSessionTitle"], "G7 S1");
    assert!(
        img_item["sessionId"].is_null(),
        "锚候选行未绑定会话 → sessionId null"
    );
    let pdf_item = item_of(&bob_items, &up_pdf);
    assert_eq!(
        pdf_item["contextSessionId"],
        s1.to_string(),
        "G2 非图锚协作可见"
    );
    let steer_item = item_of(&bob_items, &up_steer);
    assert_eq!(
        steer_item["contextSessionId"],
        s1.to_string(),
        "G2-b STEER 附件协作可见"
    );
    let bob_bound = item_of(&bob_items, &bound_s1);
    assert_eq!(
        bob_bound["sessionId"],
        s1.to_string(),
        "绑定行 sessionId 可读会话填充"
    );
    assert_eq!(bob_bound["sessionTitle"], "G7 S1");
    assert!(
        bob_bound["contextSessionId"].is_null(),
        "绑定臂无 contextSession"
    );
    // 负例：伪造标记行不获读权（不列 + 直链 403）
    assert!(
        !id_set(&bob_data).contains(&up_forged),
        "伪造标记行不得列给 bob"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_forged}"), &bob_token).await,
        StatusCode::FORBIDDEN,
        "伪造标记行不获读权：直链 403"
    );
    // 负例：不可读会话 S2 的绑定/锚行不列 + 直链 403
    assert!(!id_set(&bob_data).contains(&bound_s2));
    assert!(!id_set(&bob_data).contains(&up_s2));
    assert_eq!(
        get_status(&app, &format!("/api/files/{bound_s2}"), &bob_token).await,
        StatusCode::FORBIDDEN,
        "S2 绑定产物 bob 直链 403"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_s2}"), &bob_token).await,
        StatusCode::FORBIDDEN,
        "S2 锚定上传 bob 直链 403"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_plain}"), &bob_token).await,
        StatusCode::FORBIDDEN,
        "无锚孤儿上传 bob 直链 403"
    );
    // 负例（绑定不可读会话但锚在可读会话——不变式红线）：bound_s2 绑定 S2（bob 不可读），
    // 在 bob 可读的 S1 里写入其同 id 锚行 → 读路径绑定短路 403 ⇒ 列表也不得列。
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&bound_s2, "image/png"),
        anchor_meta(&bound_s2, "image/png"),
    )
    .await;
    let bob_after_anchor = list_ok(&app, &bob_token, "").await;
    assert_eq!(
        id_set(&bob_after_anchor),
        bob_expect,
        "绑定不可读会话但锚在可读会话 → 不列（列表 ⊆ 可下载不变式）"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{bound_s2}"), &bob_token).await,
        StatusCode::FORBIDDEN,
        "绑定不可读会话但锚在可读会话 → 读路径绑定短路 403（与列表不列同口径）"
    );

    // ---- erin（S1 editor grant）：与 bob 同可见面（R 的 grant 臂 viewer ∪ editor） ----
    let erin_data = list_ok(&app, &erin_token, "").await;
    assert_eq!(
        id_set(&erin_data),
        bob_expect,
        "editor grant 与 viewer 同列（grant 臂 viewer ∪ editor）"
    );
    for it in &items_of(&erin_data) {
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &erin_token).await,
            StatusCode::OK,
            "不变式：erin 列表行 {id} 必可下载"
        );
    }

    // ---- carol（普通团队成员，无 grant / 无 manage_any）：团队可见会话仍不可读 ----
    let carol_data = list_ok(&app, &carol_token, "").await;
    assert!(
        items_of(&carol_data).is_empty(),
        "普通团队成员对团队可见会话 can_read=false → S1 空：{carol_data}"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_img}"), &carol_token).await,
        StatusCode::FORBIDDEN,
        "普通团队成员直链 403"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{bound_s1}"), &carol_token).await,
        StatusCode::FORBIDDEN
    );

    // ---- dave（team_admin，manage_any 团队）：R = 团队全部会话 → 绑定 + 锚候选 ----
    let dave_expect = set_of(&[
        bound_s1.clone(),
        bound_s2.clone(),
        up_img.clone(),
        up_pdf.clone(),
        up_steer.clone(),
        up_s2.clone(),
    ]);
    let dave_data = list_ok(&app, &dave_token, "").await;
    assert_eq!(
        id_set(&dave_data),
        dave_expect,
        "dave S1 = manage_any 团队会话绑定+锚候选"
    );
    for it in &items_of(&dave_data) {
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &dave_token).await,
            StatusCode::OK,
            "不变式：dave 列表行 {id} 必可下载"
        );
    }
    assert!(
        !id_set(&dave_data).contains(&up_forged),
        "伪造标记行不列给 dave"
    );
    let dave_items = items_of(&dave_data);
    let dave_bound_s2 = item_of(&dave_items, &bound_s2);
    assert_eq!(
        dave_bound_s2["sessionId"],
        s2.to_string(),
        "manage_any 可读 S2 → sessionId 填充"
    );
    let dave_s2_upload = item_of(&dave_items, &up_s2);
    assert_eq!(
        dave_s2_upload["contextSessionId"],
        s2.to_string(),
        "manage_any 可读 S2 → contextSession 命中"
    );

    // ---- 平台管理员（非成员）：S1 无列表旁路（空）；直链既有管理员直读 200 不变 ----
    let plat_data = list_ok(&app, &plat_token, "").await;
    assert!(
        items_of(&plat_data).is_empty(),
        "平台管理员非成员无列表旁路：{plat_data}"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_img}"), &plat_token).await,
        StatusCode::OK,
        "GET /api/files/{{id}} 既有平台管理员直读不变（列表 ⊂ 直链）"
    );
    assert_eq!(
        get_status(
            &app,
            &format!("/api/sessions/{s1}/attachments"),
            &plat_token
        )
        .await,
        StatusCode::FORBIDDEN,
        "平台管理员非会话成员 S2 → 403（load_session_ctx 无旁路）"
    );
}

// ---------------------------------------------------------------------------
// 2. R(me) 镜像：跨租户 / 死租户 / 租户创建者非成员 / archived 团队
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s1_r_mirror_cross_tenant_dead_tenant_creator_and_archived_team() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let admin_token = sign_access_token(org.admin_user);

    let alice = org.add_account("g7-alice").await;
    org.add_team_member(alice, "team_member").await;
    let alice_token = token_of(&org, "g7-alice").await;
    let pa = seed_project(&org.state, org.tenant, org.team, org.admin_user).await;
    let pra = seed_provider(&org.state, org.tenant, org.team, org.admin_user).await;
    let s_alice = create_session(&app, &alice_token, org.team, pa, pra, "A 会话").await;
    let alice_pdf = upload_ok(&app, &alice_token, org.team, "alice.pdf", PDF).await;
    append_event(
        &org.state,
        s_alice,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&alice_pdf, "application/pdf"),
        anchor_meta(&alice_pdf, "application/pdf"),
    )
    .await;

    // 租户 B：eve 为创建者；随后移除其 team_members 行 → 「租户创建者非成员臂」
    let (tenant_b, team_b, eve) = create_tenant(
        &app,
        &org.state,
        &admin_token,
        "g7-tenant-b",
        "g7-eve",
        "pw-eve-123456",
    )
    .await;
    remove_team_membership(&org.state, team_b, eve).await;
    let eve_token = sign_access_token(eve);
    let pb = seed_project(&org.state, tenant_b, team_b, eve).await;
    let prb = seed_provider(&org.state, tenant_b, team_b, eve).await;
    let s_eve = create_session(&app, &eve_token, team_b, pb, prb, "B 会话 eve").await;
    let eve_pdf = upload_ok(&app, &eve_token, team_b, "eve.pdf", PDF).await;
    append_event(
        &org.state,
        s_eve,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&eve_pdf, "application/pdf"),
        anchor_meta(&eve_pdf, "application/pdf"),
    )
    .await;
    // 跨租户锚（负例）：tenant B 会话事件引用 tenant A 的 alice_pdf（meta 锚齐全）
    append_event(
        &org.state,
        s_eve,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&alice_pdf, "application/pdf"),
        anchor_meta(&alice_pdf, "application/pdf"),
    )
    .await;
    // frank：tenant B 团队成员，建会话 S_f 并锚定自己的 frank_pdf
    let frank = org.add_account("g7-frank").await;
    add_team_member_in(&org.state, tenant_b, team_b, frank, "team_member", eve).await;
    let frank_token = sign_access_token(frank);
    let s_frank = create_session(&app, &frank_token, team_b, pb, prb, "B 会话 frank").await;
    let frank_pdf = upload_ok(&app, &frank_token, team_b, "frank.pdf", PDF).await;
    append_event(
        &org.state,
        s_frank,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&frank_pdf, "application/pdf"),
        anchor_meta(&frank_pdf, "application/pdf"),
    )
    .await;

    // eve（创建者非成员）：R = owner 会话(s_eve) ∪ manage_any 团队(team_b) 会话(s_frank)
    // → 锚候选臂列出 eve_pdf（owner 分支·OwnArm 租户门因无成员行不覆盖）与 frank_pdf
    //（manage_any 臂）；跨租户锚 alice_pdf 不列（session_ids_of_row 租户过滤）。
    let eve_data = list_ok(&app, &eve_token, "").await;
    assert_eq!(
        id_set(&eve_data),
        set_of(&[eve_pdf.clone(), frank_pdf.clone()]),
        "eve S1 = 自身锚定上传 + 创建者非成员 manage_any 协作行；跨租户锚不列"
    );
    let eve_items = items_of(&eve_data);
    for it in &eve_items {
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &eve_token).await,
            StatusCode::OK,
            "不变式：eve 列表行 {id} 必可下载"
        );
    }
    let frank_item = item_of(&eve_items, &frank_pdf);
    assert_eq!(frank_item["ownerUserId"], frank.to_string());
    assert_eq!(frank_item["contextSessionId"], s_frank.to_string());
    assert_eq!(frank_item["contextSessionTitle"], "B 会话 frank");
    assert_eq!(
        get_status(&app, &format!("/api/files/{alice_pdf}"), &eve_token).await,
        StatusCode::FORBIDDEN,
        "跨租户锚不产生读权：eve GET alice_pdf 403"
    );

    // 死租户：zed（tenant C）
    let (tenant_c, team_c, zed) = create_tenant(
        &app,
        &org.state,
        &admin_token,
        "g7-tenant-c",
        "g7-zed",
        "pw-zed-123456",
    )
    .await;
    let zed_token = sign_access_token(zed);
    let pc = seed_project(&org.state, tenant_c, team_c, zed).await;
    let prc = seed_provider(&org.state, tenant_c, team_c, zed).await;
    let s_zed = create_session(&app, &zed_token, team_c, pc, prc, "C 会话").await;
    let zed_png = upload_ok(&app, &zed_token, team_c, "zed.png", PNG).await;
    append_event(
        &org.state,
        s_zed,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&zed_png, "image/png"),
        anchor_meta(&zed_png, "image/png"),
    )
    .await;
    assert_eq!(
        id_set(&list_ok(&app, &zed_token, "").await),
        one(&zed_png),
        "停用前对照：zed S1 可见自身行"
    );
    let (status, _, bytes) = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/platform/tenants/{tenant_c}"),
            &admin_token,
            serde_json::json!({ "enabled": false }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "停用租户 200: {}",
        String::from_utf8_lossy(&bytes)
    );
    let zed_data = list_ok(&app, &zed_token, "").await;
    assert!(
        items_of(&zed_data).is_empty(),
        "死租户：S1 经 aliveMemberTenants 收窄 → 不列：{zed_data}"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{zed_png}"), &zed_token).await,
        StatusCode::OK,
        "死租户直链既有属主读语义不变（列表 ⊂ 直链）"
    );
    let (status, _, _) = send(
        &app,
        get_req(&format!("/api/sessions/{s_zed}/attachments"), &zed_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "死租户 S2 → 404（load_session_ctx 终态门）"
    );

    // 死租户属主行不得经「跨租户可读会话里的同形标记/锚」上浮（OwnArm 租户门 +
    // CollabArm 关联判定 is_associated_with_readable_session；session_ids_of_row
    // 按附件租户过滤 → 死租户 E 的附件在 A 租户会话里无归属）。
    let zoe = org.add_account("g7-zoe").await;
    org.add_team_member(zoe, "team_member").await; // zoe 兼 org.team（A 活租户）成员
    let zoe_token = sign_access_token(zoe);
    let (tenant_e, team_e, _zoe_admin) = create_tenant(
        &app,
        &org.state,
        &admin_token,
        "g7-tenant-e",
        "g7-zoe",
        "pw-zoe-123456",
    )
    .await;
    let zoe_dead = upload_ok(&app, &zoe_token, team_e, "zoe-dead.png", PNG).await;
    let (status, _, bytes) = send(
        &app,
        json_req(
            Method::PATCH,
            &format!("/api/platform/tenants/{tenant_e}"),
            &admin_token,
            serde_json::json!({ "enabled": false }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "停用租户 E 200: {}",
        String::from_utf8_lossy(&bytes)
    );
    let s_zoe = create_session(&app, &zoe_token, org.team, pa, pra, "A 会话 zoe").await;
    let zoe_live = upload_ok(&app, &zoe_token, org.team, "zoe-live.pdf", PDF).await;
    // A 租户可读会话里写入死租户附件 id 的标记行 + meta 锚（跨租户引用）
    append_event(
        &org.state,
        s_zoe,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&zoe_dead, "image/png"),
        anchor_meta(&zoe_dead, "image/png"),
    )
    .await;
    append_event(
        &org.state,
        s_zoe,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&zoe_live, "application/pdf"),
        anchor_meta(&zoe_live, "application/pdf"),
    )
    .await;
    let zoe_data = list_ok(&app, &zoe_token, "").await;
    assert_eq!(
        id_set(&zoe_data),
        one(&zoe_live),
        "死租户属主行不因活租户会话里的同形引用上浮（列表 = 活租户本人臂行只有 zoe_live）"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{zoe_dead}"), &zoe_token).await,
        StatusCode::OK,
        "死租户直链属主读既有语义不变（列表 ⊂ 直链）"
    );

    // archived 团队：team_b 归档 → eve 的 manage_any 臂消失（load_team None）→
    // frank_pdf 从列表消失；eve 自身 owner 臂（不看 archived）仍在 → eve_pdf 保留。
    archive_team(&org.state, team_b).await;
    // archive 路径只失效团队成员缓存（invalidate_team_members）；eve 是租户创建者
    // 非成员（不在成员行内）——其 team_access 30s 缓存需等 TTL/显式失效。这里显式
    // 失效以断言稳态（列表侧 manage_any_teams 由未归档候选即时排除 archived 团队）。
    org.state
        .authz
        .invalidate_user(eve)
        .await
        .unwrap_or_else(|e| panic!("缓存失效失败: {e}"));
    let eve_after = list_ok(&app, &eve_token, "").await;
    assert_eq!(
        id_set(&eve_after),
        one(&eve_pdf),
        "archived 团队：manage_any 臂出界（frank_pdf 消失）；属主臂不受影响"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{frank_pdf}"), &eve_token).await,
        StatusCode::FORBIDDEN,
        "archived 团队后 eve 不再可读 frank_pdf"
    );
}

// ---------------------------------------------------------------------------
// 3. 过滤 / scope / 游标 / 参数校验
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s1_filters_scope_cursor_and_validation() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g7-alice").await;
    org.add_team_member(alice, "team_member").await;
    let bob = org.add_account("g7-bob").await;
    org.add_team_member(bob, "team_member").await;
    let alice_token = token_of(&org, "g7-alice").await;
    let bob_token = token_of(&org, "g7-bob").await;

    let project = seed_project(&org.state, org.tenant, org.team, org.admin_user).await;
    let provider = seed_provider(&org.state, org.tenant, org.team, org.admin_user).await;
    let s1 = create_session(
        &app,
        &alice_token,
        org.team,
        project,
        provider,
        "G7 过滤会话",
    )
    .await;

    // alice 的 5 张 PNG + 1 PDF + 1 特殊名 PNG + 2 个产物（vision/workspace）
    let mut png_ids: Vec<String> = Vec::new();
    for name in [
        "photo one.PNG",
        "photo two.PNG",
        "photo three.PNG",
        "photo four.PNG",
        "photo five.PNG",
    ] {
        png_ids.push(upload_ok(&app, &alice_token, org.team, name, PNG).await);
    }
    let pdf_id = upload_ok(&app, &alice_token, org.team, "report.pdf", PDF).await;
    let pct_id = upload_ok(&app, &alice_token, org.team, "100%_done.png", PNG).await;
    let vision_id = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        Some(org.team),
        org.tenant,
        alice,
        None,
        "vision-crop-abc.png",
        PNG,
    )
    .await;
    let ws_id = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_WORKSPACE_ARTIFACT,
        Some(org.team),
        org.tenant,
        alice,
        None,
        "out.txt",
        b"workspace-file",
    )
    .await;
    // bob 在 alice 的会话 S1 里绑定一个产物 + 锚定一个 PDF（scope=shared 面）
    let bob_bound = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        Some(org.team),
        org.tenant,
        bob,
        Some(s1),
        "bob-bound.png",
        PNG,
    )
    .await;
    let bob_pdf = upload_ok(&app, &bob_token, org.team, "bob.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&bob_pdf, "application/pdf"),
        anchor_meta(&bob_pdf, "application/pdf"),
    )
    .await;

    // 全集
    let mut alice_owned: Vec<String> = png_ids.to_vec();
    alice_owned.push(pdf_id.clone());
    alice_owned.push(pct_id.clone());
    alice_owned.push(vision_id.clone());
    alice_owned.push(ws_id.clone());
    let alice_data = list_ok(&app, &alice_token, "").await;
    let alice_all: HashSet<String> = alice_owned.iter().cloned().collect();
    assert_eq!(
        id_set(&alice_data),
        set_of(
            &[
                alice_owned.clone(),
                vec![bob_bound.clone(), bob_pdf.clone()]
            ]
            .concat()
        ),
        "alice 全集 = 自有全部 + 协作可见（S1 owner 的可读会话）"
    );

    // kind 过滤
    let kind2 = list_ok(&app, &alice_token, "kind=2").await;
    assert_eq!(
        id_set(&kind2),
        set_of(&[pdf_id.clone(), bob_pdf.clone()]),
        "kind=2 = PDF 类"
    );
    let kind3 = list_ok(&app, &alice_token, "kind=3").await;
    assert_eq!(id_set(&kind3), one(&ws_id), "kind=3 = 非图文件");
    let kind1 = list_ok(&app, &alice_token, "kind=1").await;
    let expect_kind1: HashSet<String> = png_ids
        .iter()
        .cloned()
        .chain([pct_id.clone(), vision_id.clone(), bob_bound.clone()])
        .collect();
    assert_eq!(id_set(&kind1), expect_kind1, "kind=1 = 图片类");

    // origin 过滤
    let origin2 = list_ok(&app, &alice_token, "origin=2").await;
    assert_eq!(
        id_set(&origin2),
        set_of(&[vision_id.clone(), bob_bound.clone()]),
        "origin=2 vision 产物"
    );
    let origin3 = list_ok(&app, &alice_token, "origin=3").await;
    assert_eq!(id_set(&origin3), one(&ws_id), "origin=3 工作区产物");
    let origin1 = list_ok(&app, &alice_token, "origin=1").await;
    let expect_origin1: HashSet<String> = png_ids
        .iter()
        .cloned()
        .chain([pdf_id.clone(), pct_id.clone(), bob_pdf.clone()])
        .collect();
    assert_eq!(id_set(&origin1), expect_origin1, "origin=1 上传");

    // session_id 过滤：S1（bob 的绑定/锚定行也绑定/锚在 S1，但 session_id 过滤只匹配
    // 存储绑定列：bob_bound 的绑定是 S1；bob_pdf 绑定 NULL → 不匹配）
    let by_s1 = list_ok(&app, &alice_token, &format!("session_id={s1}")).await;
    assert_eq!(id_set(&by_s1), one(&bob_bound), "session_id=绑定列精确匹配");
    // session_id=none → 未绑定会话的行（全部上传 + 未绑定产物）
    let by_none = list_ok(&app, &alice_token, "session_id=none").await;
    let expect_none: HashSet<String> = png_ids
        .iter()
        .cloned()
        .chain([
            pdf_id.clone(),
            pct_id.clone(),
            vision_id.clone(),
            ws_id.clone(),
            bob_pdf.clone(),
        ])
        .collect();
    assert_eq!(id_set(&by_none), expect_none, "session_id=none 未关联会话");
    // 非法 uuid → 空页（200，无 1001）
    let bad_sid = list_ok(&app, &alice_token, "session_id=not-a-uuid").await;
    assert!(
        items_of(&bad_sid).is_empty(),
        "非法 session_id → 空页：{bad_sid}"
    );
    let ghost_sid = list_ok(
        &app,
        &alice_token,
        &format!("session_id={}", Uuid::now_v7()),
    )
    .await;
    assert!(
        items_of(&ghost_sid).is_empty(),
        "不存在会话 uuid → 空页（不区分存在性）"
    );

    // q 搜索（大小写不敏感 + 通配符转义）
    let q_report = list_ok(&app, &alice_token, "q=REPORT").await;
    assert_eq!(
        id_set(&q_report),
        one(&pdf_id),
        "q 大小写不敏感子串（display_name）"
    );
    let q_bob = list_ok(&app, &alice_token, "q=Bob").await;
    assert_eq!(
        id_set(&q_bob),
        set_of(&[bob_pdf.clone(), bob_bound.clone()]),
        "q 命中协作可见上行（bob.pdf / bob-bound.png）"
    );
    let q_pct = list_ok(&app, &alice_token, "q=100%25").await; // URL: %25 = '%'
    assert_eq!(
        id_set(&q_pct),
        one(&pct_id),
        "q 的 % 被转义为字面量（非通配符全命中）"
    );
    let q_under = list_ok(&app, &alice_token, "q=a_b").await;
    assert!(
        items_of(&q_under).is_empty(),
        "q 的 _ 被转义为字面量（不匹配 photo one 等）: {q_under}"
    );
    let q_sub = list_ok(&app, &alice_token, "q=photo_one").await;
    assert_eq!(
        id_set(&q_sub),
        set_of(&[png_ids[0].clone()]),
        "q 命中 display_name（空白已 sanitize 为下划线）"
    );
    let q_space = list_ok(&app, &alice_token, "q=photo%20one").await;
    assert!(
        items_of(&q_space).is_empty(),
        "q 按展示名（空白折 '_'）字面匹配：带空格的词不命中: {q_space}"
    );

    // scope 过滤：mine = owner=me；shared = owner≠me 的协作可见行；两者不交且并集=全集
    let mine = list_ok(&app, &alice_token, "scope=mine").await;
    assert_eq!(id_set(&mine), alice_all, "scope=mine 仅本人属主");
    let shared = list_ok(&app, &alice_token, "scope=shared").await;
    assert_eq!(
        id_set(&shared),
        set_of(&[bob_bound.clone(), bob_pdf.clone()]),
        "scope=shared 仅协作可见（owner≠me）"
    );
    let shared_items = items_of(&shared);
    let shared_item = item_of(&shared_items, &bob_pdf);
    assert_eq!(shared_item["ownerUserId"], bob.to_string());
    assert_eq!(
        shared_item["contextSessionId"],
        s1.to_string(),
        "协作锚行 contextSession"
    );

    // 游标分页：limit=2 翻完全集 → 不重不漏
    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let q = match &cursor {
            Some(c) => format!("limit=2&before={}", urlencode(c)),
            None => "limit=2".to_string(),
        };
        let data = list_ok(&app, &alice_token, &q).await;
        let items = items_of(&data);
        assert!(items.len() <= 2, "limit=2 生效");
        for it in &items {
            seen.push(it["id"].as_str().unwrap_or_default().to_string());
        }
        match data["nextCursor"].as_str() {
            Some(c) if !c.is_empty() => {
                assert!(c.contains('|'), "复合游标形态 <rfc3339>|<uuid>：{c}");
                cursor = Some(c.to_string());
            }
            _ => break,
        }
    }
    assert_eq!(seen.len(), alice_owned.len() + 2, "翻页总条数 = 全集");
    let seen_set: HashSet<String> = seen.iter().cloned().collect();
    assert_eq!(seen_set.len(), seen.len(), "翻页不重复");
    assert_eq!(
        seen_set,
        set_of(
            &[
                alice_owned.clone(),
                vec![bob_bound.clone(), bob_pdf.clone()]
            ]
            .concat()
        ),
        "翻页不遗漏"
    );

    // 参数校验：非法 kind/origin/scope → 1001（400）；kind=abc → 1001
    for bad in [
        "kind=9",
        "kind=0",
        "kind=abc",
        "origin=5",
        "origin=-1",
        "scope=bogus",
    ] {
        let (status, json) = get_json(&app, &format!("/api/attachments?{bad}"), &alice_token).await;
        assert_eq!(json["code"], 1001, "{bad} 应 1001：{json}");
        assert!(status.is_client_error(), "{bad} HTTP 4xx：{status}");
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 4. S2 会话附件端点
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s2_session_attachments_owner_collab_nonmember_and_probe_guards() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g7-alice").await;
    org.add_team_member(alice, "team_member").await;
    let bob = org.add_account("g7-bob").await;
    org.add_team_member(bob, "team_member").await;
    let carol = org.add_account("g7-carol").await;
    org.add_team_member(carol, "team_member").await;
    let alice_token = token_of(&org, "g7-alice").await;
    let bob_token = token_of(&org, "g7-bob").await;
    let carol_token = token_of(&org, "g7-carol").await;

    let project = seed_project(&org.state, org.tenant, org.team, org.admin_user).await;
    let provider = seed_provider(&org.state, org.tenant, org.team, org.admin_user).await;
    let s1 = create_session(
        &app,
        &alice_token,
        org.team,
        project,
        provider,
        "G7 S2 会话",
    )
    .await;
    let s2 = create_session(
        &app,
        &alice_token,
        org.team,
        project,
        provider,
        "G7 S2 私有",
    )
    .await;
    put_grants(
        &app,
        &alice_token,
        org.team,
        s1,
        serde_json::json!([{ "userId": bob.to_string(), "relation": "viewer" }]),
    )
    .await;

    let bound_s1 = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        None,
        org.tenant,
        alice,
        Some(s1),
        "vision-crop-s2.png",
        PNG,
    )
    .await;
    let up_img = upload_ok(&app, &alice_token, org.team, "img.png", PNG).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_img, "image/png"),
        anchor_meta(&up_img, "image/png"),
    )
    .await;
    let up_pdf = upload_ok(&app, &alice_token, org.team, "doc.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_pdf, "application/pdf"),
        anchor_meta(&up_pdf, "application/pdf"),
    )
    .await;
    let up_steer = upload_ok(&app, &alice_token, org.team, "steer.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::STEER,
        transcript::EventRole::USER,
        note_line(&up_steer, "application/pdf"),
        anchor_meta(&up_steer, "application/pdf"),
    )
    .await;
    // S2 内锚定（bob 不可读）：只在 alice 的 S2 清单出现
    let up_s2 = upload_ok(&app, &alice_token, org.team, "s2only.png", PNG).await;
    append_event(
        &org.state,
        s2,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_s2, "image/png"),
        anchor_meta(&up_s2, "image/png"),
    )
    .await;
    // 伪造标记行（无 meta 锚）：S1 文本里引用 alice 的孤儿上传
    let up_forged = upload_ok(&app, &alice_token, org.team, "forged-s2.png", PNG).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&up_forged, "image/png"),
        serde_json::json!({ "parts": [] }),
    )
    .await;
    // bob 的不可读绑定孤儿行：bob 自有产物绑定到 alice 的私有 S2（S1 列表防探测用例）
    let _bob_bound_s2 = store_bound(
        &org.state,
        attachments::artifact::ORIGIN_VISION_ARTIFACT,
        None,
        org.tenant,
        bob,
        Some(s2),
        "bob-bound-s2.png",
        PNG,
    )
    .await;

    // ---- 属主 alice：S1 清单 = 绑定 + 锚候选（含伪造靶行——属主可读，属自我噪音） ----
    let (status, data) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments"),
        &alice_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主 S2 200: {data}");
    let data = data["data"].clone();
    let items = items_of(&data);
    let ids: HashSet<String> = items
        .iter()
        .map(|it| it["id"].as_str().unwrap_or_default().to_string())
        .collect();
    for must in [&bound_s1, &up_img, &up_pdf, &up_steer] {
        assert!(ids.contains(must), "属主 S2 应含 {must}：{ids:?}");
    }
    assert!(!ids.contains(&up_s2), "S2 内锚定行不出现在 S1 清单");
    assert!(
        !ids.contains(&_bob_bound_s2),
        "他行绑定 S2 不出现在 S1 清单（bob 非属主，alice 非行属主但 S2 可读——绑定 S2 不在 S1 候选）"
    );
    for it in &items {
        assert_no_leak_fields(it);
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(
            it["sessionId"],
            s1.to_string(),
            "S2 全部行 sessionId=S（统一 S2 语境）"
        );
        assert_eq!(it["sessionTitle"], "G7 S2 会话");
        assert!(it["contextSessionId"].is_null(), "S2 contextSession 不填");
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &alice_token).await,
            StatusCode::OK,
            "不变式：属主 S2 列表行 {id} 必可下载"
        );
    }

    // ---- bob（viewer）：绑定 + 锚候选（图 / 非图 / STEER）；伪造靶不列 ----
    let (status, body) =
        get_json(&app, &format!("/api/sessions/{s1}/attachments"), &bob_token).await;
    assert_eq!(status, StatusCode::OK, "协作者 S2 200: {body}");
    let bob_data = body["data"].clone();
    assert_eq!(
        id_set(&bob_data),
        set_of(&[
            bound_s1.clone(),
            up_img.clone(),
            up_pdf.clone(),
            up_steer.clone()
        ]),
        "协作者 S2 = 绑定 + 可读锚候选（G2 非图与 STEER 入列；伪造不列）"
    );
    for it in &items_of(&bob_data) {
        let id = it["id"].as_str().unwrap_or_default();
        assert_eq!(it["sessionId"], s1.to_string(), "S2 行 sessionId=S");
        assert_eq!(
            get_status(&app, &format!("/api/files/{id}"), &bob_token).await,
            StatusCode::OK,
            "不变式：协作者 S2 列表行 {id} GET 200（列出集 = 可下载集）"
        );
    }
    // 伪造靶与 S2 私有行：bob 不在 S2 列表且直链 403
    assert!(!id_set(&bob_data).contains(&up_forged));
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_forged}"), &bob_token).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{up_s2}"), &bob_token).await,
        StatusCode::FORBIDDEN
    );

    // ---- 不可读会话 / 无权 / 不存在 ----
    let (status, _) = get_json(&app, &format!("/api/sessions/{s2}/attachments"), &bob_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "S2 不可读会话 → 403");
    let (status, _) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments"),
        &carol_token,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "普通团队成员 → 403");
    let (status, _) = get_json(
        &app,
        &format!("/api/sessions/{}/attachments", Uuid::now_v7()),
        &alice_token,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "幽灵会话 → 404");
    // 未认证
    let (status, _, _) = send(
        &app,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/sessions/{s1}/attachments"))
            .body(Body::empty())
            .unwrap_or_else(|e| panic!("构造请求失败: {e}")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "未认证 → 401");

    // ---- S2 过滤与游标（bob 视角 kind=2 / q / limit=1 翻页） ----
    let (status, body) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments?kind=2"),
        &bob_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        id_set(&body["data"]),
        set_of(&[up_pdf.clone(), up_steer.clone()]),
        "S2 kind=2 = 非图 PDF 锚候选"
    );
    let (status, body) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments?limit=1"),
        &bob_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let first = items_of(&body["data"]);
    assert_eq!(first.len(), 1, "S2 limit=1 生效");
    let cursor = body["data"]["nextCursor"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(cursor.contains('|'), "S2 复合游标：{cursor}");
    let (status, body2) = get_json(
        &app,
        &format!(
            "/api/sessions/{s1}/attachments?limit=10&before={}",
            urlencode(&cursor)
        ),
        &bob_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let all_ids: HashSet<String> = items_of(&body["data"])
        .iter()
        .chain(items_of(&body2["data"]).iter())
        .map(|it| it["id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(all_ids.len(), 4, "S2 翻页不重不漏 4 行");
    // kind/origin 非法 → 1001
    let (_, bad) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments?kind=9"),
        &bob_token,
    )
    .await;
    assert_eq!(bad["code"], 1001, "S2 非法 kind → 1001：{bad}");

    // ---- S1 防探测（D-316-12）：bob 的不可读绑定行在 bob 自己的 S1 列表可见但
    // sessionId/sessionTitle 不填充（S2 不可读）；直链 200（属主 bob） ----
    let bob_mine = list_ok(&app, &bob_token, "scope=mine").await;
    let bob_items = items_of(&bob_mine);
    let bob_bound_item = item_of(&bob_items, &_bob_bound_s2);
    assert!(
        bob_bound_item["sessionId"].is_null(),
        "绑定会话不可读 → sessionId null（防探测，不泄露会话存在性/标题）：{bob_bound_item}"
    );
    assert!(bob_bound_item["sessionTitle"].is_null());
    assert_eq!(
        bob_bound_item["teamId"],
        serde_json::Value::Null,
        "行 team_id NULL 且绑定会话不可读 → teamId null（不参与）"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{_bob_bound_s2}"), &bob_token).await,
        StatusCode::OK,
        "属主直读 200（列表 ⊆ 直链）"
    );
}

// ---------------------------------------------------------------------------
// 5. F-1 回归（安全评审 Low）：候选行先可读判定再计数（不可读候选不得挤掉可读旧行）
// ---------------------------------------------------------------------------

/// F-1 判别回归：erin（S1 editor）上传 41 个未绑定未锚定附件并在 S1 文本里植入合法
/// 标记行（对 bob 全部 `is_readable_by=false`，且均比 X 新）；alice 在 S1 锚定的旧 PDF X
/// 必须仍出现在 bob(viewer) 的 S1 `limit=5` 与 S2 `limit=5` 列表中（修复前 Arm C / S2
/// Arm 2 候选先 `.limit(limit+1)` 截断窗口，被 6 条 erin 新行占满 → X 被挤出且
/// nextCursor 提前 null）。
#[tokio::test]
async fn f1_unreadable_candidate_padding_does_not_evict_readable_older_rows() {
    let org = minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let alice = org.add_account("g7-f1-alice").await;
    org.add_team_member(alice, "team_member").await;
    let bob = org.add_account("g7-f1-bob").await;
    org.add_team_member(bob, "team_member").await;
    let erin = org.add_account("g7-f1-erin").await;
    org.add_team_member(erin, "team_member").await;
    let alice_token = token_of(&org, "g7-f1-alice").await;
    let bob_token = token_of(&org, "g7-f1-bob").await;
    let erin_token = token_of(&org, "g7-f1-erin").await;

    let project = seed_project(&org.state, org.tenant, org.team, org.admin_user).await;
    let provider = seed_provider(&org.state, org.tenant, org.team, org.admin_user).await;
    let s1 = create_session(&app, &alice_token, org.team, project, provider, "F-1 会话").await;
    put_grants(
        &app,
        &alice_token,
        org.team,
        s1,
        serde_json::json!([
            { "userId": bob.to_string(), "relation": "viewer" },
            { "userId": erin.to_string(), "relation": "editor" },
        ]),
    )
    .await;

    // ① X：alice 在 S1 锚定的旧 PDF（较旧，F-1 靶行）
    let x = upload_ok(&app, &alice_token, org.team, "old-shared.pdf", PDF).await;
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        note_line(&x, "application/pdf"),
        anchor_meta(&x, "application/pdf"),
    )
    .await;

    // ② erin（editor）上传 41 个未绑定未锚定附件（均比 X 新），并在 S1 文本植入合法标记行
    let mut erin_ids: Vec<String> = Vec::new();
    for i in 0..41 {
        erin_ids
            .push(upload_ok(&app, &erin_token, org.team, &format!("pad-{i:02}.pdf"), PDF).await);
    }
    let pad_text = erin_ids
        .iter()
        .map(|id| note_line(id, "application/pdf"))
        .collect::<Vec<_>>()
        .join("\n");
    append_event(
        &org.state,
        s1,
        transcript::EventKind::MESSAGE,
        transcript::EventRole::USER,
        pad_text,
        serde_json::json!({ "parts": [] }),
    )
    .await;

    // 对照：X 对 bob 可直链下载；erin 的未锚定填充行对 bob 403（不可读候选来源）
    assert_eq!(
        get_status(&app, &format!("/api/files/{x}"), &bob_token).await,
        StatusCode::OK,
        "X 对 bob（S1 viewer）可下载"
    );
    assert_eq!(
        get_status(&app, &format!("/api/files/{}", erin_ids[0]), &bob_token).await,
        StatusCode::FORBIDDEN,
        "erin 的未锚定填充行对 bob 不可下载"
    );

    // ③ S1：bob limit=5 列表须含 X（修复前窗口=limit+1=6 条全被 erin 新行占满 → 空且
    // nextCursor=null）
    let s1_data = list_ok(&app, &bob_token, "limit=5").await;
    let s1_items = items_of(&s1_data);
    assert_eq!(
        s1_items.len(),
        1,
        "bob S1 仅 X 一条可读行（填充行被可读判定过滤、不占窗口）：{s1_data}"
    );
    assert_eq!(
        s1_items[0]["id"], x,
        "F-1：不可读候选不得挤掉较旧的可读锚定行 X：{s1_data}"
    );
    assert!(
        s1_data["nextCursor"].is_null(),
        "过滤后无更多可读行 → nextCursor null：{s1_data}"
    );
    // 对照：大页 limit=200 同样只含 X（填充行从不入列——列表 ⊆ 可下载不变式）
    let s1_full = list_ok(&app, &bob_token, "limit=200").await;
    assert_eq!(id_set(&s1_full), one(&x), "bob S1 limit=200 全集 = {{X}}");

    // ④ S2 会话版同型：bob limit=5 会话附件列表须含 X
    let (status, body) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments?limit=5"),
        &bob_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bob S2 200: {body}");
    let s2_items = items_of(&body["data"]);
    assert_eq!(
        s2_items.len(),
        1,
        "bob S2 仅 X 一条可读行（填充行被可读判定过滤）：{body}"
    );
    assert_eq!(
        s2_items[0]["id"], x,
        "F-1（S2）：不可读候选不得挤掉较旧的可读锚定行 X：{body}"
    );
    assert!(
        body["data"]["nextCursor"].is_null(),
        "S2 过滤后无更多可读行 → nextCursor null：{body}"
    );

    // 属主视角对照：alice S2 limit=5 亦含 X（erin 的未锚定填充行对 alice 同样不可读）
    let (status, body_owner) = get_json(
        &app,
        &format!("/api/sessions/{s1}/attachments?limit=5"),
        &alice_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice S2 200: {body_owner}");
    let owner_items = items_of(&body_owner["data"]);
    assert_eq!(
        owner_items.len(),
        1,
        "alice S2 limit=5 仅 X（不可读填充行不占窗口）：{body_owner}"
    );
    assert_eq!(
        owner_items[0]["id"], x,
        "属主 alice S2 limit=5 亦须含 X：{body_owner}"
    );
}
