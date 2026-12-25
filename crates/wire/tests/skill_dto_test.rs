//! skill 协议面测试（二期 skill P2 Task 4）：SkillDto camelCase 序列化/
//! 能力名常量/版本不动反向断言（本域纯 REST 无 SSE 变体——"加变体才 bump"
//! 协议流程读法，wire lib.rs:7）。断言形态纪律：panic! 宏 / unwrap_or_default，
//! 禁 unwrap/expect。
use wire::{CAPABILITY_SKILL, PROTOCOL_VERSION, SkillDto};

/// 全字段样本（version 有值形态；无 content——全文走 GET /content 专用回读）。
fn dto() -> SkillDto {
    SkillDto {
        id: "sk-1".into(),
        team_id: "t-1".into(),
        slug: "repo-search".into(),
        display_name: "仓库检索".into(),
        version: Some("1.2.0".into()),
        description: "Search the repo fast".into(),
        tags: vec!["demo".into()],
        allowed_tools: vec!["alpha".into(), "beta".into()],
        trigger_only: true,
        builtin: false,
        enabled: true,
        plugin_id: None,
        created_at: "2026-12-06T00:00:00Z".into(),
        updated_at: "2026-12-06T00:01:00Z".into(),
    }
}

#[test]
fn skill_dto_serializes_camel_case() {
    let json = serde_json::to_value(dto()).unwrap_or_default();
    assert_eq!(
        json["allowedTools"],
        serde_json::json!(["alpha", "beta"]),
        "allowedTools camelCase：{json}"
    );
    assert_eq!(json["triggerOnly"], true, "triggerOnly camelCase：{json}");
    assert_eq!(
        json["createdAt"], "2026-12-06T00:00:00Z",
        "createdAt camelCase：{json}"
    );
    assert!(
        !json
            .as_object()
            .map(|m| m.contains_key("content"))
            .unwrap_or(true),
        "列表 DTO 不得携带 content 全文（全文走 GET /api/skills/{{id}}/content）：{json}"
    );
    // 往返保真
    let back: SkillDto =
        serde_json::from_value(json).unwrap_or_else(|_| panic!("SkillDto 反序列化失败"));
    assert_eq!(
        back.allowed_tools,
        vec!["alpha".to_string(), "beta".to_string()]
    );
    assert_eq!(back.version.as_deref(), Some("1.2.0"));
    assert!(back.trigger_only);
}

#[test]
fn capability_skill_name() {
    assert_eq!(CAPABILITY_SKILL, "skill");
}

/// 反向断言（防误 bump）：skill 域纯 REST 无 SSE 变体，本域自身不驱动版本号
/// ——版本随全协议变体面走（组织与权限基座 Task 4.2 组织权限 DTO 组 bump 至 7）。
#[test]
fn protocol_version_unchanged() {
    assert_eq!(
        PROTOCOL_VERSION, 8,
        "版本由加变体面统一驱动（skill 域自身无变体不单独 bump）"
    );
}
