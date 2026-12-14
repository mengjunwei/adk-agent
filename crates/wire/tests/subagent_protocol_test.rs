//! 子代理协议 v4 测试（subagent P3 Task 4）：版本常量/能力名/三变体 serde 形态/
//! DTO 往返。断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use wire::{CAPABILITY_SUBAGENT, PROTOCOL_VERSION, SseEvent, SubagentSnapshot};

/// 全字段快照样本（Option 一 Some 一 None——覆盖 skip 序列化两形态）。
fn snapshot() -> SubagentSnapshot {
    SubagentSnapshot {
        id: "sub-1".into(),
        name: "researcher".into(),
        agent: "goal".into(),
        status: "running".into(),
        mode: "fresh".into(),
        session_id: "subagent-sub-1".into(),
        parent_session_id: "parent-s".into(),
        depth: 1,
        runs: 1,
        task: "调研锁定源码契约".into(),
        result_preview: Some("部分产出".into()),
        error_preview: None,
        tool_count: None,
        current_tool: None,
        diff_stats: None,
        notify_parent: true,
        created_at: "2026-12-06T00:00:00Z".into(),
        updated_at: "2026-12-06T00:01:00Z".into(),
    }
}

#[test]
fn protocol_version_tracks_variant_batches() {
    // 每轮加变体 bump 由各批次断言同步（v4 子代理三变体 → v5 ApprovalResolved
    // → v6 running 状态链 subagent_running → v7 组织与权限基座 Task 4.2
    // 组织权限 DTO 组）
    assert_eq!(
        PROTOCOL_VERSION, 8,
        "组织与权限基座 Task 4.2（组织权限 DTO 组）起为 v7"
    );
}

#[test]
fn capability_subagent_name() {
    assert_eq!(CAPABILITY_SUBAGENT, "subagent");
}

#[test]
fn subagent_variants_serialize_snake_case_camel_fields() {
    let cases = [
        (
            "subagent_started",
            SseEvent::SubagentStarted {
                subagent: snapshot(),
            },
        ),
        (
            "subagent_running",
            SseEvent::SubagentRunning {
                subagent: snapshot(),
            },
        ),
        (
            "subagent_finished",
            SseEvent::SubagentFinished {
                subagent: snapshot(),
            },
        ),
        (
            "subagent_waiting_approval",
            SseEvent::SubagentWaitingApproval {
                subagent: snapshot(),
            },
        ),
    ];
    for (tag, ev) in cases {
        let json = serde_json::to_string(&ev).unwrap_or_default();
        assert!(
            json.contains(&format!("\"type\":\"{tag}\"")),
            "{tag} 序列化 type tag 缺失：{json}"
        );
        assert!(
            json.contains("sessionId") && json.contains("resultPreview"),
            "{tag} 字段应 camelCase（sessionId/resultPreview）：{json}"
        );
    }
}

#[test]
fn snapshot_dto_roundtrip() {
    let s = snapshot();
    let json = serde_json::to_string(&s).unwrap_or_default();
    let back: SubagentSnapshot =
        serde_json::from_str(&json).unwrap_or_else(|_| panic!("DTO 往返解析失败：{json}"));
    assert_eq!(back.id, s.id);
    assert_eq!(back.status, s.status);
    assert_eq!(back.result_preview, s.result_preview);
    assert_eq!(back.error_preview, s.error_preview);

    // None 字段 skip 序列化（json 无该键；反序列化回 None）
    let mut minimal = snapshot();
    minimal.result_preview = None;
    let json = serde_json::to_string(&minimal).unwrap_or_default();
    assert!(
        !json.contains("resultPreview"),
        "None 字段应 skip 序列化：{json}"
    );
    let back: SubagentSnapshot =
        serde_json::from_str(&json).unwrap_or_else(|_| panic!("None 形态解析失败：{json}"));
    assert_eq!(back.result_preview, None, "None 往返保 None");
}

/// mode 字段透出（fork Task 4）：DTO 往返两取值 + SSE 三变体序列化携带 mode。
/// 加字段非破坏——恒写入无 `#[serde(default)]`，旧客户端未知字段忽略。
#[test]
fn snapshot_mode_field_roundtrip() {
    // DTO 往返："fresh" 与 "fork" 两取值各自保真
    for mode in ["fresh", "fork"] {
        let mut s = snapshot();
        s.mode = mode.into();
        let json = serde_json::to_string(&s).unwrap_or_default();
        assert!(
            json.contains(&format!("\"mode\":\"{mode}\"")),
            "mode 字段应恒写入（camelCase 自同形）：{json}"
        );
        let back: SubagentSnapshot =
            serde_json::from_str(&json).unwrap_or_else(|_| panic!("mode 往返解析失败：{json}"));
        assert_eq!(back.mode, mode, "mode 往返保真：{mode}");
    }

    // SSE 子代理变体序列化自动携带 mode 字段（快照字段扩展透传）
    let cases = [
        SseEvent::SubagentStarted {
            subagent: snapshot(),
        },
        SseEvent::SubagentRunning {
            subagent: snapshot(),
        },
        SseEvent::SubagentFinished {
            subagent: snapshot(),
        },
        SseEvent::SubagentWaitingApproval {
            subagent: snapshot(),
        },
    ];
    for ev in cases {
        let json = serde_json::to_string(&ev).unwrap_or_default();
        assert!(
            json.contains("\"mode\":\"fresh\""),
            "SSE 变体应携带 mode 字段：{json}"
        );
    }
}
