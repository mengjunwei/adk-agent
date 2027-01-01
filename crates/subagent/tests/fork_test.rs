//! fork 复制引擎行为测试（fork 计划 Task 2）：完整前缀复制 + fork- 标注 / 未闭合
//! tool_call 尾部修剪 / partial 尾部修剪 / 业务行双防线跳过 / state_delta 保留 /
//! 条数与字节超限拒绝（先限后写）/ 空父合法 / 大块重外置。
//!
//! 夹具沿 transcript_test 形态：test_sqlite 业务库 + local 对象存储；父/子会话行
//! 直插，父会话 codec 行直写 transcript.append（meta JSON 键 snake_case——codec
//! RowMeta serde 无 rename_all，fork.rs 同口径 JSON 层探测）。
//!
//! 断言形态纪律：panic! 宏 / unwrap_or_default / is_ok / is_err，禁 unwrap/expect。
use adk_core::subagent::{FORK_INVOCATION_PREFIX, SUBAGENT_REFUSED_CODE};
use adk_core::{FunctionResponseData, Part};
use config::StorageSection;
use db_entities::{session_events, sessions, users};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use subagent::fork::{ForkCopyStats, copy_parent_prefix};
use transcript::{EventKind, EventRole, NewSessionEvent, SessionEvent, TranscriptStore};
use util::AppResult;
use uuid::Uuid;

/// 默认上限面（与 config SubagentSection fork 两字段默认值同口径）。
const FULL_LIMITS: (usize, usize) = (2000, 4_194_304);

async fn setup() -> AppResult<(db_core::Database, transcript::storage::ObjectStorage)> {
    let db = db_core::Database::test_sqlite().await?;
    db_migration::migrate(&db).await?;
    let root = std::env::temp_dir().join(format!("adk-fork-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let store = transcript::storage::ObjectStorage::new(&StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
        ..Default::default()
    })?;
    Ok((db, store))
}

/// 独立会话行（users + sessions；append 需要会话行存在）。
async fn seed_session(db: &db_core::Database) -> AppResult<Uuid> {
    use sea_orm::Set;
    let tenant = uuid::Uuid::now_v7();
    // teams.tenant_id FK→tenants——租户行先行
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        name: Set(format!("fork-test-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    let user = users::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        // username 全局 UNIQUE（uq_users_username）：一测多种子（父+子会话）各带唯一名
        username: Set(Some(format!("u1-{}", uuid::Uuid::now_v7().simple()))),
        password_hash: Set("x".into()),
        display_name: Set("u1".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    let sid = uuid::Uuid::now_v7();
    // 会话自组织基座迁移起归属团队：先补 teams 父行（FK→teams）
    let team = uuid::Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("fork-test-team".into()),
        created_by: Set(user.id),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    // 供应商行（sessions.provider_id 必选语义 FK 父行）
    let provider = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("fork-test-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(user.id),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    // 默认项目行（sessions.project_id 必选语义 FK 父行）
    let project = uuid::Uuid::now_v7();
    db_entities::projects::ActiveModel {
        id: Set(project),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(user.id),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        workspace: Set(None), // 工作区 provision 元数据（item229 P1）
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    sessions::ActiveModel {
        id: Set(sid),
        tenant_id: Set(tenant),
        owner_user_id: Set(user.id),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
        title: Set(Some("t".into())),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(chrono::Utc::now()),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(db.conn())
    .await
    .map_err(|e| util::AppError::Database(e.to_string()))?;
    Ok(sid)
}

/// codec 行 meta（RowMeta JSON 形态：serde 无 rename_all——键 snake_case）。
fn codec_meta(
    invocation: &str,
    author: &str,
    partial: bool,
    parts: Vec<Value>,
    state_delta: Value,
) -> Value {
    json!({
        "id": format!("parent:1:{invocation}"),
        "timestamp": "2026-12-06T00:00:00Z",
        "invocation_id": invocation,
        "branch": "",
        "author": author,
        "actions": {
            "state_delta": state_delta,
            "artifact_delta": {},
            "skip_summarization": false,
        },
        "parts": parts,
        "partial": partial,
        "turn_complete": !partial,
        "long_running_tool_ids": [],
        "provider_metadata": {},
    })
}

/// FunctionCall part（锁定源码 types.rs untagged 序列化权威形态——to_value 生成）。
fn call_part(id: &str) -> Value {
    serde_json::to_value(Part::FunctionCall {
        name: "t".into(),
        args: json!({}),
        id: Some(id.into()),
        thought_signature: None,
    })
    .unwrap_or_default()
}

/// FunctionResponse part（function_response 字段 camelCase 键——to_value 生成）。
fn response_part(id: &str) -> Value {
    serde_json::to_value(Part::FunctionResponse {
        function_response: FunctionResponseData {
            name: "t".into(),
            response: json!({"ok": true}),
            inline_data: Vec::new(),
            file_data: Vec::new(),
        },
        id: Some(id.into()),
        annotations: None,
    })
    .unwrap_or_default()
}

/// codec 行构造（kind/role/text/meta 直定）。
fn codec_row(kind: i16, role: Option<i16>, text: Option<&str>, meta: Value) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role,
        agent_path: String::new(),
        text: text.map(str::to_string),
        content_ref: None,
        content_digest: None,
        meta: Some(meta),
        input_tokens: None,
        output_tokens: None,
    }
}

/// 业务行构造（agent 翻译层形态：meta 非 RowMeta）。
fn business_row(kind: i16, text: &str) -> NewSessionEvent {
    NewSessionEvent {
        kind,
        role: Some(EventRole::SYSTEM),
        agent_path: String::new(),
        text: Some(text.into()),
        content_ref: None,
        content_digest: None,
        meta: None,
        input_tokens: None,
        output_tokens: None,
    }
}

async fn append_rows(ts: &TranscriptStore, sid: Uuid, rows: &mut Vec<NewSessionEvent>) {
    if let Err(e) = ts.append(sid, rows).await {
        panic!("父会话预置失败：{e:?}");
    }
}

async fn must_copy(
    ts: &TranscriptStore,
    parent: Uuid,
    child: Uuid,
    limits: (usize, usize),
) -> ForkCopyStats {
    match copy_parent_prefix(ts, parent, child, limits).await {
        Ok(s) => s,
        Err(e) => panic!("copy 失败：{} {}", e.code, e.message),
    }
}

async fn must_read(ts: &TranscriptStore, sid: Uuid) -> Vec<SessionEvent> {
    // limit 用 i64::MAX 口径：sqlite 方言把 LIMIT 绑定为 i64——u64::MAX 溢出
    match ts.read(sid, 0, i64::MAX as u64).await {
        Ok(v) => v,
        Err(e) => panic!("会话回读失败：{e:?}"),
    }
}

/// 断言 invocation_id 带 fork- 前缀（期望值 = 前缀 + 原值）。
fn assert_fork_prefix(row: &SessionEvent, orig: &str) {
    let want = format!("{FORK_INVOCATION_PREFIX}{orig}");
    let got = row
        .meta
        .as_ref()
        .and_then(|m| m.get("invocation_id"))
        .and_then(Value::as_str);
    assert_eq!(got, Some(want.as_str()), "invocation_id 应为 {want}");
}

#[tokio::test]
async fn fork_copies_complete_history_with_prefix() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("你好"),
                codec_meta("inv-1", "user", false, vec![], json!({})),
            ),
            codec_row(
                EventKind::TOOL_CALL,
                Some(EventRole::ASSISTANT),
                Some("我来查"),
                codec_meta(
                    "inv-2",
                    "model",
                    false,
                    vec![call_part("call-1")],
                    json!({}),
                ),
            ),
            codec_row(
                EventKind::TOOL_RESULT,
                Some(EventRole::TOOL),
                Some("查到了"),
                codec_meta(
                    "inv-3",
                    "tool",
                    false,
                    vec![response_part("call-1")],
                    json!({}),
                ),
            ),
        ],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.copied_events, 3, "3 行全复制");
    assert_eq!(stats.trimmed_tail, 0, "配对完整无修剪");
    assert_eq!(stats.src_ordinal, 3, "复制点游标 = 父 max ordinal");
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 3);
    assert_eq!(copied[0].ordinal, 1, "子会话 ordinal 从 1 重排");
    assert_eq!(copied[1].ordinal, 2);
    assert_eq!(copied[2].ordinal, 3);
    assert_fork_prefix(&copied[0], "inv-1");
    assert_fork_prefix(&copied[1], "inv-2");
    assert_fork_prefix(&copied[2], "inv-3");
    assert_eq!(copied[0].text.as_deref(), Some("你好"));
    assert_eq!(copied[1].text.as_deref(), Some("我来查"));
    assert_eq!(copied[2].text.as_deref(), Some("查到了"));
}

#[tokio::test]
async fn fork_trims_unclosed_tool_call_tail() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("q"),
                codec_meta("inv-1", "user", false, vec![], json!({})),
            ),
            codec_row(
                EventKind::TOOL_CALL,
                Some(EventRole::ASSISTANT),
                None,
                codec_meta(
                    "inv-2",
                    "model",
                    false,
                    vec![call_part("call-1")],
                    json!({}),
                ),
            ),
            codec_row(
                EventKind::TOOL_RESULT,
                Some(EventRole::TOOL),
                Some("r"),
                codec_meta(
                    "inv-3",
                    "tool",
                    false,
                    vec![response_part("call-1")],
                    json!({}),
                ),
            ),
            // 尾部未闭合：call-2 无应答
            codec_row(
                EventKind::TOOL_CALL,
                Some(EventRole::ASSISTANT),
                None,
                codec_meta(
                    "inv-4",
                    "model",
                    false,
                    vec![call_part("call-2")],
                    json!({}),
                ),
            ),
            // 其后 1 行 model 行（随未闭合段一并剪除）
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::ASSISTANT),
                Some("尾巴"),
                codec_meta("inv-5", "model", false, vec![], json!({})),
            ),
        ],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.trimmed_tail, 2, "未配对 call-2 起 2 行剪除");
    assert_eq!(stats.copied_events, 3, "只保留其前 3 行");
    assert_eq!(
        stats.src_ordinal, 5,
        "游标 = 复制时刻父 max ordinal（含被剪尾部行——as it stands 快照上界）"
    );
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 3, "子会话不含未闭合段");
    assert_fork_prefix(&copied[2], "inv-3");
    assert_eq!(copied[2].text.as_deref(), Some("r"), "最后保留行是 inv-3");
}

#[tokio::test]
async fn fork_trims_partial_tail() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("q"),
                codec_meta("inv-1", "user", false, vec![], json!({})),
            ),
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::ASSISTANT),
                Some("流式中"),
                codec_meta("inv-2", "model", true, vec![], json!({})),
            ),
        ],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.trimmed_tail, 1, "partial 尾行剪除");
    assert_eq!(stats.copied_events, 1);
    assert_eq!(stats.src_ordinal, 2, "游标含被剪 partial 行");
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 1);
    assert_fork_prefix(&copied[0], "inv-1");
}

#[tokio::test]
async fn fork_skips_business_rows() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![
            // meta None（非 RowMeta 形态）——meta 探测防线
            business_row(EventKind::RUN_STARTED, "run started"),
            // 完整 RowMeta 形态 meta 但 kind=CHECKPOINT——kind 兜底防线
            codec_row(
                EventKind::CHECKPOINT,
                Some(EventRole::SYSTEM),
                Some("ckpt"),
                codec_meta("inv-ck", "system", false, vec![], json!({})),
            ),
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("q"),
                codec_meta("inv-1", "user", false, vec![], json!({})),
            ),
        ],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.copied_events, 1, "业务行两条全跳");
    assert_eq!(stats.src_ordinal, 3, "游标含被跳业务行");
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].kind, EventKind::MESSAGE);
    assert_fork_prefix(&copied[0], "inv-1");
}

#[tokio::test]
async fn fork_preserves_state_delta_mid_history() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("q1"),
                codec_meta("inv-1", "user", false, vec![], json!({})),
            ),
            // 中段 state_delta 行（session state 复制语义）
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::ASSISTANT),
                Some("记下了"),
                codec_meta("inv-2", "model", false, vec![], json!({"k": "v"})),
            ),
            codec_row(
                EventKind::MESSAGE,
                Some(EventRole::USER),
                Some("q2"),
                codec_meta("inv-3", "user", false, vec![], json!({})),
            ),
        ],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.src_ordinal, 3, "游标 = 父 max ordinal");
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 3);
    let delta = copied[1]
        .meta
        .as_ref()
        .and_then(|m| m.get("actions"))
        .and_then(|a| a.get("state_delta"));
    assert_eq!(delta, Some(&json!({"k": "v"})), "state_delta 原样保留");
}

#[tokio::test]
async fn fork_refuses_over_event_limit() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut (0..3)
            .map(|i| {
                codec_row(
                    EventKind::MESSAGE,
                    Some(EventRole::USER),
                    Some("m"),
                    codec_meta(&format!("inv-{i}"), "user", false, vec![], json!({})),
                )
            })
            .collect(),
    )
    .await;
    let result = copy_parent_prefix(&ts, parent, child, (2, FULL_LIMITS.1)).await;
    let Err(e) = result else {
        panic!("超条数上限应拒绝")
    };
    assert_eq!(e.code, SUBAGENT_REFUSED_CODE, "拒绝面透协议码");
    assert!(
        must_read(&ts, child).await.is_empty(),
        "先限后写——子会话零行"
    );
}

#[tokio::test]
async fn fork_refuses_over_text_bytes() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    append_rows(
        &ts,
        parent,
        &mut vec![codec_row(
            EventKind::MESSAGE,
            Some(EventRole::USER),
            Some(&"x".repeat(1000)),
            codec_meta("inv-1", "user", false, vec![], json!({})),
        )],
    )
    .await;
    let result = copy_parent_prefix(&ts, parent, child, (FULL_LIMITS.0, 10)).await;
    let Err(e) = result else {
        panic!("超字节上限应拒绝")
    };
    assert_eq!(e.code, SUBAGENT_REFUSED_CODE);
    assert!(
        must_read(&ts, child).await.is_empty(),
        "先限后写——子会话零行"
    );
}

#[tokio::test]
async fn fork_empty_parent_ok() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.copied_events, 0, "空父合法——零统计");
    assert_eq!(stats.copied_text_bytes, 0);
    assert_eq!(stats.trimmed_tail, 0);
    assert_eq!(stats.src_ordinal, 0, "零事件游标 0");
    assert!(must_read(&ts, child).await.is_empty());
}

#[tokio::test]
async fn fork_large_text_reexternalized() {
    let Ok((db, storage)) = setup().await else {
        panic!("夹具失败")
    };
    let Ok(parent) = seed_session(&db).await else {
        panic!("种子父会话失败")
    };
    let Ok(child) = seed_session(&db).await else {
        panic!("种子子会话失败")
    };
    let ts = TranscriptStore::new(db.clone(), storage);
    let big = "a".repeat(70_000); // > INLINE_LIMIT 64KB
    append_rows(
        &ts,
        parent,
        &mut vec![codec_row(
            EventKind::MESSAGE,
            Some(EventRole::USER),
            Some(&big),
            codec_meta("inv-1", "user", false, vec![], json!({})),
        )],
    )
    .await;
    let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
    assert_eq!(stats.copied_text_bytes, 70_000);
    // 直查 DB 行：append 对 >64KB 重外置——text 列清空、content_ref 指向子会话 key
    let Ok(rows) = session_events::Entity::find()
        .filter(session_events::Column::SessionId.eq(child))
        .all(db.conn())
        .await
    else {
        panic!("子会话 DB 行直查失败")
    };
    assert_eq!(rows.len(), 1);
    assert!(rows[0].text.is_none(), "外置后 text 列清空");
    let reference = rows[0].content_ref.as_deref().unwrap_or_default();
    assert!(
        reference.starts_with(&format!("events/{child}/")),
        "重外置 key 应在子会话前缀下，实际 {reference}"
    );
    // read hydrate 契约：外置行全文无感恢复
    let copied = must_read(&ts, child).await;
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].text.as_deref(), Some(big.as_str()));
}

/// FunctionResponse part 带 inline_data（item 282 C-3：新落库形态 `data` 为 base64 字符串，
/// 存量形态为 u8 数字数组——两形态 fork 尾部配对都必须识别该应答）。
fn inline_response_part(id: &str, data: Value) -> Value {
    json!({
        "functionResponse": {
            "name": "screenshot",
            "response": {"ok": true},
            "inline_data": [{"mime_type": "image/png", "data": data}]
        },
        "id": id
    })
}

/// item 282 C-3 回归锁：TOOL_RESULT 行 FunctionResponse 带 inline_data 时，fork 的
/// 未闭合尾部配对判定仍须把其 id 记为已应答——经 codec::parts_from_meta_json 双读
/// 兼容（base64 字符串与存量数字数组同解）。修复前 base64 形态解析失败 → 配不上
/// 对 → 误剪已闭合历史。
#[tokio::test]
async fn fork_pairs_inline_data_tool_results_both_storage_forms() {
    for data in [
        json!("iVBORw0KGgo="),
        json!([137, 80, 78, 71, 13, 10, 26, 10]),
    ] {
        let Ok((db, storage)) = setup().await else {
            panic!("夹具失败")
        };
        let Ok(parent) = seed_session(&db).await else {
            panic!("种子父会话失败")
        };
        let Ok(child) = seed_session(&db).await else {
            panic!("种子子会话失败")
        };
        let ts = TranscriptStore::new(db.clone(), storage);
        append_rows(
            &ts,
            parent,
            &mut vec![
                codec_row(
                    EventKind::MESSAGE,
                    Some(EventRole::USER),
                    Some("看截图"),
                    codec_meta("inv-1", "user", false, vec![], json!({})),
                ),
                codec_row(
                    EventKind::TOOL_CALL,
                    Some(EventRole::ASSISTANT),
                    None,
                    codec_meta(
                        "inv-2",
                        "model",
                        false,
                        vec![call_part("call-1")],
                        json!({}),
                    ),
                ),
                codec_row(
                    EventKind::TOOL_RESULT,
                    Some(EventRole::TOOL),
                    None,
                    codec_meta(
                        "inv-3",
                        "tool",
                        false,
                        vec![inline_response_part("call-1", data.clone())],
                        json!({}),
                    ),
                ),
                codec_row(
                    EventKind::TOOL_CALL,
                    Some(EventRole::ASSISTANT),
                    None,
                    codec_meta(
                        "inv-4",
                        "model",
                        false,
                        vec![call_part("call-2")],
                        json!({}),
                    ),
                ),
                codec_row(
                    EventKind::TOOL_RESULT,
                    Some(EventRole::TOOL),
                    None,
                    codec_meta(
                        "inv-5",
                        "tool",
                        false,
                        vec![inline_response_part("call-2", data.clone())],
                        json!({}),
                    ),
                ),
            ],
        )
        .await;
        let stats = must_copy(&ts, parent, child, FULL_LIMITS).await;
        assert_eq!(
            stats.trimmed_tail, 0,
            "inline_data 工具结果行应计为已应答（形态：{data}）"
        );
        assert_eq!(stats.copied_events, 5, "5 行全复制（形态：{data}）");
        let copied = must_read(&ts, child).await;
        assert_eq!(copied.len(), 5);
        let meta = copied[2].meta.clone().unwrap_or(Value::Null);
        assert_eq!(
            meta["parts"][0]["functionResponse"]["inline_data"][0]["data"], data,
            "复制后 meta 原样保留（不重编码、不丢字节）"
        );
    }
}
