//! 附件库协议面测试（item 316 G7 / B-8 / T-4）：AttachmentDto camelCase 序列化、
//! 字段型与 Option null 形态、`Page<AttachmentDto>`、PROTOCOL_VERSION == 8 反向断言
//! （纯 REST 只读面，无 SSE 新变体——"加变体才 bump" 协议流程读法，wire lib.rs:7）。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use wire::{AttachmentDto, PROTOCOL_VERSION, Page};

fn dto() -> AttachmentDto {
    AttachmentDto {
        id: "att-1".into(),
        kind: 1,
        mime: "image/png".into(),
        size: 48213,
        filename: "My Photo.png".into(),
        digest: "9f2c".into(),
        created_at: "2027-01-01T07:12:33.123456Z".into(),
        tenant_id: "ten-1".into(),
        team_id: Some("team-1".into()),
        session_id: Some("sess-1".into()),
        session_title: Some("画图四步".into()),
        origin: 2,
        owner_user_id: "u-1".into(),
        context_session_id: Some("sess-2".into()),
        context_session_title: Some("来源会话".into()),
    }
}

#[test]
fn attachment_dto_serializes_camel_case_and_exact_keys() {
    let json = serde_json::to_value(dto()).unwrap_or_default();
    assert_eq!(json["id"], "att-1");
    assert_eq!(json["kind"], 1);
    assert_eq!(json["mime"], "image/png");
    assert_eq!(json["size"], 48213);
    assert_eq!(json["filename"], "My Photo.png");
    assert_eq!(json["digest"], "9f2c");
    assert_eq!(json["createdAt"], "2027-01-01T07:12:33.123456Z");
    assert_eq!(json["tenantId"], "ten-1");
    assert_eq!(json["teamId"], "team-1");
    assert_eq!(json["sessionId"], "sess-1");
    assert_eq!(json["sessionTitle"], "画图四步");
    assert_eq!(json["origin"], 2);
    assert_eq!(json["ownerUserId"], "u-1");
    assert_eq!(json["contextSessionId"], "sess-2");
    assert_eq!(json["contextSessionTitle"], "来源会话");
    // 红线：DTO 不得暴露存储 key / URL / total（S-3 信息暴露面）
    if let Some(obj) = json.as_object() {
        for forbidden in ["objectKey", "object_key", "url", "downloadUrl", "total"] {
            assert!(
                !obj.contains_key(forbidden),
                "AttachmentDto 不得携带 {forbidden}：{json}"
            );
        }
    }
    // 往返保真
    let back: AttachmentDto =
        serde_json::from_value(json).unwrap_or_else(|_| panic!("AttachmentDto 反序列化失败"));
    assert_eq!(back.filename, "My Photo.png");
    assert_eq!(back.owner_user_id, "u-1");
    assert_eq!(back.context_session_id.as_deref(), Some("sess-2"));
}

#[test]
fn attachment_dto_optional_fields_default_to_null_or_absent() {
    // 旧客户端/最小载荷：可选字段缺省可反序列化，长字段为 null。
    let raw = serde_json::json!({
        "id": "att-2",
        "kind": 3,
        "mime": "application/octet-stream",
        "size": 0,
        "filename": "a.bin",
        "digest": "00",
        "createdAt": "2027-01-01T00:00:00Z",
        "tenantId": "ten-1",
        "ownerUserId": "u-1"
    });
    let parsed: AttachmentDto =
        serde_json::from_value(raw).unwrap_or_else(|e| panic!("最小载荷反序列化失败：{e}"));
    assert_eq!(parsed.origin, 0);
    assert!(parsed.team_id.is_none());
    assert!(parsed.session_id.is_none());
    assert!(parsed.session_title.is_none());
    assert!(parsed.context_session_id.is_none());
    assert!(parsed.context_session_title.is_none());
    let json = serde_json::to_value(&parsed).unwrap_or_default();
    assert!(
        json["sessionId"].is_null(),
        "Option None 序列化为 null：{json}"
    );
    assert!(json["contextSessionId"].is_null());
}

#[test]
fn page_of_attachment_dto_roundtrips() {
    let page = Page {
        items: vec![dto()],
        next_cursor: Some("2027-01-01T07:12:33.123456Z|att-1".into()),
    };
    let json = serde_json::to_value(&page).unwrap_or_default();
    assert_eq!(json["nextCursor"], "2027-01-01T07:12:33.123456Z|att-1");
    assert_eq!(json["items"][0]["ownerUserId"], "u-1");
    let back: Page<AttachmentDto> = serde_json::from_value(json)
        .unwrap_or_else(|e| panic!("Page<AttachmentDto> 反序列化失败：{e}"));
    assert_eq!(back.items.len(), 1);
    assert!(back.next_cursor.is_some());
}

/// 反向断言（防误 bump）：附件库域纯 REST 只读面、无 SSE 新变体，不 bump 协议版本。
#[test]
fn protocol_version_unchanged() {
    assert_eq!(
        PROTOCOL_VERSION, 8,
        "附件库域纯 REST 无 SSE 变体，不驱动协议版本"
    );
}
