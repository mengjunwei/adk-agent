//! goal 协议增补测试（协议 v2，best-practices §12.6 流程）：
//! GoalSnapshot DTO + SseEvent::GoalUpdated 变体 + PROTOCOL_VERSION bump + capabilities 能力名常量。
use ts_rs::TS;
use wire::dto::GoalSnapshot;
use wire::sse::SseEvent;

/// 测试夹具：五态 snake_case 状态串由调用方给定（DTO 的 status 是 String，取值域由注释定稿）。
fn goal_snapshot_fixture(status: &str) -> GoalSnapshot {
    GoalSnapshot {
        goal_id: "g-1".into(),
        session_id: "s-1".into(),
        objective: "整理仓库目录".into(),
        status: status.into(),
        pause_reason: if status == "paused" {
            Some("等待人工审批".into())
        } else {
            None
        },
        token_budget: None,
        tokens_used: 320,
        run_seq: 2,
        consecutive_empty_runs: 0,
        time_used_seconds: 600,
        created_at: "2026-12-06T00:00:00Z".into(),
        updated_at: "2026-12-06T00:10:00Z".into(),
    }
}

#[test]
fn goal_updated_serializes_with_tag() {
    let ev = SseEvent::GoalUpdated {
        goal: goal_snapshot_fixture("budget_limited"),
    };
    let j = serde_json::to_value(&ev).unwrap_or_default();
    assert_eq!(j["type"], "goal_updated", "snake_case 事件 tag");
    assert_eq!(j["goal"]["status"], "budget_limited", "snake_case 状态串");
    assert_eq!(j["goal"]["tokensUsed"], 320, "字段 camelCase");
    // 前端消费面：反序列化回读同型（未知 type 一律忽略的约定不依赖本变体解析成功）
    let back: SseEvent = serde_json::from_value(j).unwrap_or(SseEvent::TextDelta {
        delta: String::new(),
    });
    assert!(
        matches!(back, SseEvent::GoalUpdated { .. }),
        "GoalUpdated 往返必须还原"
    );
}

#[test]
fn goal_snapshot_roundtrip() {
    let snapshot = goal_snapshot_fixture("paused");
    let json = serde_json::to_value(&snapshot).unwrap_or_default();
    assert_eq!(json["goalId"], "g-1");
    assert_eq!(json["sessionId"], "s-1");
    assert_eq!(json["status"], "paused");
    assert_eq!(json["pauseReason"], "等待人工审批");
    assert!(
        json["tokenBudget"].is_null(),
        "无预算时 tokenBudget 为 null"
    );
    assert_eq!(json["tokensUsed"], 320);
    assert_eq!(json["runSeq"], 2);
    assert_eq!(json["consecutiveEmptyRuns"], 0);
    assert_eq!(json["createdAt"], "2026-12-06T00:00:00Z");
    let back: GoalSnapshot =
        serde_json::from_value(json).unwrap_or_else(|_| panic!("GoalSnapshot 反序列化失败"));
    assert_eq!(back.goal_id, "g-1");
    assert_eq!(back.status, "paused");
    assert_eq!(back.run_seq, 2);
    // ts-rs 导出冒烟（照 wire 既有 TS 测试形态：导出调用成功即过）
    let dir = std::env::temp_dir().join("goal-snapshot-export-check");
    let _ = std::fs::remove_dir_all(&dir);
    let dir_str = dir.to_str().unwrap_or_default().to_string();
    if let Err(e) = <GoalSnapshot as TS>::export_all_to(&dir_str) {
        panic!("GoalSnapshot TS 导出失败：{e:?}");
    }
    assert!(dir.join("GoalSnapshot.ts").exists(), "GoalSnapshot.ts 缺失");
}

#[test]
fn protocol_version_bumped() {
    // 计数 7（组织与权限基座 Task 4.2：MeDto/TenantDto/TeamDto 等组织权限 DTO
    // 组 + SessionDto 四字段 → v7；前链：running 状态链 subagent_running v6、
    // ApprovalResolved v5、subagent P3 Task 4 三变体 v4——"加变体必 bump"
    // 习惯锚点逐轮同步）
    assert_eq!(wire::PROTOCOL_VERSION, 8u32, "加变体必须 bump 协议版本");
    assert_eq!(wire::CAPABILITY_GOAL, "goal", "capabilities 能力名常量");
}
