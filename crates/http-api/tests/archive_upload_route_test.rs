//! 技能/插件压缩包上传 HTTP 集成测试：multipart 上传 → 信封码与状态码 → 磁盘 UUID
//! 目录落盘 → 同名冲突 409 + replace=true 覆盖 → 插件启停/卸载级联。
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;
use uuid::Uuid;

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            w.start_file(*name, opts)
                .unwrap_or_else(|e| panic!("zip start: {e}"));
            use std::io::Write as _;
            w.write_all(data)
                .unwrap_or_else(|e| panic!("zip write: {e}"));
        }
        w.finish().unwrap_or_else(|e| panic!("zip finish: {e}"));
    }
    buf
}

fn multipart_file(boundary: &str, filename: &str, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Vec<u8>,
    content_type: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    if let Some(ct) = content_type {
        b = b.header("content-type", ct);
    }
    let req = b
        .body(Body::from(body))
        .unwrap_or_else(|e| panic!("req build: {e}"));
    let resp = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot: {e}"));
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn token_for(user: Uuid) -> String {
    http_api::test_support::sign_access_token(user)
}

async fn tester_id(db: &db_core::Database) -> Uuid {
    db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Username.eq("tester"))
        .one(db.conn())
        .await
        .ok()
        .flatten()
        .map(|u| u.id)
        .unwrap_or_else(|| panic!("tester 用户应在夹具中"))
}

#[tokio::test]
async fn skill_upload_archive_conflict_replace_and_security_errors() {
    let (st, _tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = token_for(tester_id(&st.db).await).await;
    let boundary = "skillArcBnd";
    let ct = format!("multipart/form-data; boundary={boundary}");

    let body_md = "---\nname: http-zip-skill\ndescription: 上传安装测试\n---\n\n正文 v1\n";
    let zip1 = make_zip(&[
        ("http-zip-skill/SKILL.md", body_md.as_bytes()),
        ("http-zip-skill/references/r.md", b"REF-HTTP-1"),
    ]);
    let (code, j) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "skill.zip", &zip1),
        Some(&ct),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "上传 zip 应 200：{j}");
    assert_eq!(j["code"], 0);
    let id_str = j["data"]["id"].as_str().unwrap_or_default().to_string();
    let sid = Uuid::parse_str(&id_str).unwrap_or_else(|e| panic!("uuid: {e}"));
    let skill_svc = st.skill.as_ref().unwrap_or_else(|| panic!("skill svc"));
    assert!(
        skill_svc.materialized_path(team, sid).is_file(),
        "UUID SKILL.md 落盘"
    );
    assert!(
        skill_svc
            .materialized_path(team, sid)
            .parent()
            .is_some_and(|d| d.join("references/r.md").is_file())
    );

    // 同名非 replace → 409 + 4804 冲突码
    let (c2, j2) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "skill.zip", &zip1),
        Some(&ct),
    )
    .await;
    assert_eq!(c2, StatusCode::CONFLICT, "同名冲突应 409：{j2}");
    assert_eq!(j2["code"], 4804);
    assert!(
        j2["message"]
            .as_str()
            .unwrap_or_default()
            .contains("同名冲突")
    );

    // replace=true → 同行 id 覆盖
    let md2 = "---\nname: http-zip-skill\ndescription: 覆盖后描述\n---\n\n正文 v2\n";
    let zip2 = make_zip(&[("SKILL.md", md2.as_bytes())]);
    let (c3, j3) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload?replace=true"),
        &token,
        multipart_file(boundary, "skill.zip", &zip2),
        Some(&ct),
    )
    .await;
    assert_eq!(c3, StatusCode::OK, "replace=true 应 200：{j3}");
    assert_eq!(j3["data"]["id"].as_str(), Some(id_str.as_str()));
    assert_eq!(j3["data"]["description"].as_str(), Some("覆盖后描述"));

    // 缺 SKILL.md → 400 + 4803，错误消息含 SKILL.md
    let no_md = make_zip(&[("README.md", b"hi")]);
    let (c4, j4) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "nomd.zip", &no_md),
        Some(&ct),
    )
    .await;
    assert_eq!(c4, StatusCode::BAD_REQUEST);
    assert_eq!(j4["code"], 4803);
    assert!(
        j4["message"]
            .as_str()
            .unwrap_or_default()
            .contains("SKILL.md")
    );

    // Zip Slip → 400 + 4802
    let slip = make_zip(&[("../evil-route.txt", b"x")]);
    let (c5, j5) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "slip.zip", &slip),
        Some(&ct),
    )
    .await;
    assert_eq!(c5, StatusCode::BAD_REQUEST);
    assert_eq!(j5["code"], 4802);
}

#[tokio::test]
async fn plugin_upload_status_linkage_and_delete_cascade_over_http() {
    let (st, _tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = token_for(tester_id(&st.db).await).await;
    let boundary = "plugArcBnd";
    let ct = format!("multipart/form-data; boundary={boundary}");

    let mcp_s = serde_json::json!({ "mcpServers": { "http-plug-mcp": { "command": "echo", "args": ["ok"] } } }).to_string();
    let zip = make_zip(&[
        (
            "plugin.json",
            b"{\"name\":\"http-plug\",\"version\":\"1.0.0\"}",
        ),
        (
            "skills/http-plug-skill/SKILL.md",
            b"---\nname: http-plug-skill\ndescription: ps\n---\nbody\n",
        ),
        ("skills/http-plug-skill/references/doc.txt", b"doc-body"),
        ("mcp.json", mcp_s.as_bytes()),
    ]);
    let (c1, j1) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/plugins/upload"),
        &token,
        multipart_file(boundary, "p.zip", &zip),
        Some(&ct),
    )
    .await;
    assert_eq!(c1, StatusCode::OK, "插件上传应 200：{j1}");
    assert_eq!(j1["data"]["skillsCount"], 1);
    assert_eq!(j1["data"]["mcpCount"], 1);
    assert_eq!(
        j1["data"]["mcpServers"][0]["command"].as_str(),
        Some("echo")
    );
    let pid = Uuid::parse_str(j1["data"]["id"].as_str().unwrap_or_default())
        .unwrap_or_else(|e| panic!("pid uuid: {e}"));

    let skills = db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::PluginId.eq(pid))
        .all(st.db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(skills.len(), 1);
    assert!(skills[0].enabled);
    let sid = skills[0].id;
    assert!(
        st.skill
            .as_ref()
            .map(|s| s.materialized_path(team, sid).is_file())
            .unwrap_or(false)
    );

    // 停用联动
    let (c2, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/teams/{team}/plugins/{pid}"),
        &token,
        br#"{"enabled":false}"#.to_vec(),
        Some("application/json"),
    )
    .await;
    assert_eq!(c2, StatusCode::OK);
    let sk_off = db_entities::skills::Entity::find_by_id(sid)
        .one(st.db.conn())
        .await
        .ok()
        .flatten();
    assert!(
        sk_off.map(|m| !m.enabled).unwrap_or(false),
        "插件停用技能同步停用"
    );
    let mcp_rows_off = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::PluginId.eq(pid))
        .all(st.db.conn())
        .await
        .unwrap_or_default();
    assert_eq!(mcp_rows_off.len(), 1);
    assert!(!mcp_rows_off[0].enabled);

    // 启用恢复
    let _ = send(
        &app,
        Method::PATCH,
        &format!("/api/teams/{team}/plugins/{pid}"),
        &token,
        br#"{"enabled":true}"#.to_vec(),
        Some("application/json"),
    )
    .await;
    let sk_on = db_entities::skills::Entity::find_by_id(sid)
        .one(st.db.conn())
        .await
        .ok()
        .flatten();
    assert!(sk_on.map(|m| m.enabled).unwrap_or(false));

    // 卸载硬删级联
    let (c3, j3) = send(
        &app,
        Method::DELETE,
        &format!("/api/teams/{team}/plugins/{pid}"),
        &token,
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(c3, StatusCode::OK, "卸载 200：{j3}");
    let left_s = db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::PluginId.eq(pid))
        .all(st.db.conn())
        .await
        .unwrap_or_default();
    let left_m = db_entities::mcp_servers::Entity::find()
        .filter(db_entities::mcp_servers::Column::PluginId.eq(pid))
        .all(st.db.conn())
        .await
        .unwrap_or_default();
    assert!(
        left_s.is_empty() && left_m.is_empty(),
        "卸载后归属技能与 MCP 行清零"
    );
    assert!(
        st.skill
            .as_ref()
            .map(|s| !s.materialized_dir(team, sid).exists() && !s.package_dir(team, sid).exists())
            .unwrap_or(false)
    );
}

fn patch_zip_unix_mode(zip_bytes: &mut [u8], ext_attr: u32) {
    let pos = zip_bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .unwrap_or_else(|| panic!("central dir sig"));
    zip_bytes[pos + 4..pos + 6].copy_from_slice(&0x0314u16.to_le_bytes());
    zip_bytes[pos + 38..pos + 42].copy_from_slice(&ext_attr.to_le_bytes());
}

fn make_stored_zip_with_size(target_bytes: usize) -> Vec<u8> {
    // Stored 不压缩，快速构造指定字节量级（>业务上限或 >路由 body limit）的 zip
    let mut buf = Vec::with_capacity(target_bytes + 4096);
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file("SKILL.md", opts)
            .unwrap_or_else(|e| panic!("start SKILL: {e}"));
        use std::io::Write as _;
        w.write_all(b"---\nname: big-over-skill\ndescription: over size test\n---\nbody\n")
            .unwrap_or_else(|e| panic!("write SKILL: {e}"));
        w.start_file("big.bin", opts)
            .unwrap_or_else(|e| panic!("start big: {e}"));
        let chunk = vec![b'a'; 1024 * 1024];
        let mut written = 0usize;
        while written < target_bytes {
            w.write_all(&chunk)
                .unwrap_or_else(|e| panic!("write big: {e}"));
            written += chunk.len();
        }
        w.finish().unwrap_or_else(|e| panic!("finish zip: {e}"));
    }
    buf
}

#[tokio::test]
async fn f3_python_permissions_only_zip_over_http_returns_200() {
    let (st, _tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = token_for(tester_id(&st.db).await).await;
    let boundary = "PyZipBnd";
    let ct = format!("multipart/form-data; boundary={boundary}");

    for (i, perm) in [0o600u32, 0o644u32].into_iter().enumerate() {
        let slug = format!("py-perm-skill-{i}");
        let md_s = format!("---\nname: {slug}\ndescription: python mode\n---\nbody\n");
        let mut z = make_zip(&[("SKILL.md", md_s.as_bytes())]);
        patch_zip_unix_mode(&mut z, perm << 16);
        // 确认测试样本确实是 unix_mode 仅权限位（ftype=0）
        {
            let mut za = zip::ZipArchive::new(std::io::Cursor::new(&z))
                .unwrap_or_else(|e| panic!("read zip: {e}"));
            let f = za.by_index(0).unwrap_or_else(|e| panic!("by_index: {e}"));
            assert_eq!(f.unix_mode(), Some(perm), "样本 external_attr 只有权限位");
        }
        let (code, j) = send(
            &app,
            Method::POST,
            &format!("/api/teams/{team}/skills/upload"),
            &token,
            multipart_file(boundary, &format!("py-{i}.zip"), &z),
            Some(&ct),
        )
        .await;
        assert_eq!(
            code,
            StatusCode::OK,
            "权限位 {perm:o} Python zip 应 HTTP 200：{j}"
        );
        assert_eq!(j["code"], 0);
        assert_eq!(j["data"]["slug"].as_str(), Some(slug.as_str()));
    }
}

#[tokio::test]
async fn f6_oversize_under_and_over_body_limit_both_return_413_4801_json() {
    let (st, _tenant, team) = http_api::test_support::minimal_state().await;
    let app = http_api::build_router(st.clone());
    let token = token_for(tester_id(&st.db).await).await;
    let boundary = "SizeBnd";
    let ct = format!("multipart/form-data; boundary={boundary}");

    // 51 MiB：大于业务上限 50 MiB、小于路由 body limit（50+16=66 MiB）→ 业务层 413/4801
    let zip_51m = make_stored_zip_with_size(51 * 1024 * 1024);
    let (c1, j1) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "51m.zip", &zip_51m),
        Some(&ct),
    )
    .await;
    assert_eq!(
        c1,
        StatusCode::PAYLOAD_TOO_LARGE,
        "51MiB 应 HTTP 413，实际 {c1} {j1}"
    );
    assert_eq!(j1["code"], 4801, "51MiB 应 code 4801：{j1}");
    assert!(j1["message"].as_str().is_some_and(|m| !m.is_empty()));

    // 70 MiB：顶破路由 DefaultBodyLimit（66 MiB）→ 也必须统一 413/4801 JSON 而非 400/1001 或裸 413
    let zip_70m = make_stored_zip_with_size(70 * 1024 * 1024);
    let (c2, j2) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/skills/upload"),
        &token,
        multipart_file(boundary, "70m.zip", &zip_70m),
        Some(&ct),
    )
    .await;
    assert_eq!(
        c2,
        StatusCode::PAYLOAD_TOO_LARGE,
        "70MiB 顶破 body limit 也应 HTTP 413，实际 {c2} {j2}"
    );
    assert_eq!(j2["code"], 4801, "70MiB 应 code 4801 JSON 信封：{j2}");

    // 插件上传路由同样口径
    let (c3, j3) = send(
        &app,
        Method::POST,
        &format!("/api/teams/{team}/plugins/upload"),
        &token,
        multipart_file(boundary, "70m-p.zip", &zip_70m),
        Some(&ct),
    )
    .await;
    assert_eq!(
        c3,
        StatusCode::PAYLOAD_TOO_LARGE,
        "插件 70MiB 应 HTTP 413，实际 {c3} {j3}"
    );
    assert_eq!(j3["code"], 4801, "插件 70MiB 应 code 4801：{j3}");
}
