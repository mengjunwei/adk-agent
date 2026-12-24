//! FC/FR 配对归一化（best-practices §2.4，P1-2）：请求级 before_model 清理，
//! 规则移植自参照实现 mod.rs:213-301 并适配 adk Part 字段（FR 的 name 在
//! function_response 内层）。产物不持久化（Continue 仅替换本次请求）。
use adk_core::types::FunctionResponseData;
use adk_core::{Content, Part};
use agent::normalize::normalize_function_pairs;

fn fc(id: Option<&str>, name: &str) -> Part {
    Part::FunctionCall {
        name: name.into(),
        args: serde_json::json!({}),
        id: id.map(Into::into),
        thought_signature: None,
    }
}

fn fr(id: Option<&str>, name: &str) -> Part {
    Part::FunctionResponse {
        function_response: FunctionResponseData::new(name, serde_json::json!({ "ok": true })),
        id: id.map(Into::into),
        annotations: None,
    }
}

fn content(role: &str, parts: Vec<Part>) -> Content {
    Content {
        role: role.into(),
        parts,
    }
}

fn text_part(t: &str) -> Part {
    Part::Text {
        text: t.to_string(),
    }
}

fn fr_of(c: &Content) -> Vec<&Part> {
    c.parts.iter().collect()
}

#[test]
fn normalize_removes_orphan_function_response() {
    // user 文本 → model 文本 → function FR(id=c9)（无任何 FC）：FR 孤立被删。
    let mut contents = vec![
        content("user", vec![text_part("问题")]),
        content("model", vec![text_part("思考")]),
        content("function", vec![fr(Some("c9"), "shell")]),
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 2, "孤立 FR part 删除 1 + 删空消息 1");
    assert!(
        contents.iter().all(|c| c
            .parts
            .iter()
            .all(|p| !matches!(p, Part::FunctionResponse { .. }))),
        "不应残留任何 FR"
    );
    assert_eq!(contents.len(), 2, "删空后的 function 消息整条移除");
}

#[test]
fn normalize_removes_empty_id_response() {
    // FR(id=None) 与 FC(id=c1) 不同名不配对：空 id FR 一律视为孤立删除。
    let mut contents = vec![
        content("model", vec![fc(Some("c1"), "shell")]),
        content("function", vec![fr(None, "other_tool")]),
        content("function", vec![fr(Some("c1"), "shell")]),
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 2, "空 id FR 删除 1 + 删空消息 1");
    assert_eq!(
        contents.len(),
        2,
        "配对完整的 model+function 两条保留，空 id FR 所在消息删空移除"
    );
}

#[test]
fn normalize_drops_emptied_function_message_only() {
    // 删空后仅 role=="function" 整条移除；user/model 消息即使 parts 空也保留壳
    //（防误删 A2A 上下文，设计边界 2）。
    let mut contents = vec![
        content("user", vec![text_part("q")]),
        content("function", vec![fr(Some("zz"), "x")]),
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 2, "孤立 FR part 1 + 删空消息 1");
    assert_eq!(contents.len(), 1, "function 消息整条移除");
    assert_eq!(contents[0].role, "user");

    let mut contents2 = vec![
        content("model", vec![]),
        content("user", vec![fr(Some("zz"), "x")]),
    ];
    let _ = normalize_function_pairs(&mut contents2);
    assert!(
        contents2.iter().any(|c| c.role == "model"),
        "model 空壳保留"
    );
}

#[test]
fn normalize_backfills_aborted_response_for_orphan_call() {
    // 孤立 FC（id=c1 无对应 FR）：model 消息后插占位 FR（同 id 同名 aborted 语义）。
    let mut contents = vec![
        content("user", vec![text_part("q")]),
        content("model", vec![fc(Some("c1"), "shell")]),
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 1, "补占位 FR 计 1");
    assert_eq!(contents.len(), 3, "占位 FR 为新插入的 function 消息");
    let filler = &contents[2];
    assert_eq!(filler.role, "function");
    match &filler.parts[0] {
        Part::FunctionResponse {
            function_response,
            id,
            ..
        } => {
            assert_eq!(*id, Some("c1".into()), "占位 FR 与 FC 同 id");
            assert_eq!(function_response.name, "shell", "占位 FR 与 FC 同名");
            assert!(
                function_response.response["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("aborted")),
                "占位语义：{:?}",
                function_response.response
            );
        }
        other => panic!("应为 FunctionResponse part：{other:?}"),
    }
}

#[test]
fn normalize_synthesizes_ids_for_empty_id_calls() {
    // 同一 model 消息两个空 id FC 同名：各回写合成 id（call_s 前缀、互不相同）
    // 并配对占位 FR（防 wire 层 call_{name} 兜底撞名）。
    let mut contents = vec![content("model", vec![fc(None, "shell"), fc(None, "shell")])];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 2, "2 个 FC 各计 1");
    let ids: Vec<String> = contents[0]
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::FunctionCall { id, .. } => id.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(
        ids.iter().all(|i| i.starts_with("call_s")),
        "合成 id 前缀：{ids:?}"
    );
    assert_ne!(ids[0], ids[1], "同名 FC 的合成 id 必须互异");
    assert_eq!(contents.len(), 2, "占位 FR 消息已插入");
    let filler_ids: Vec<String> = contents[1]
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::FunctionResponse { id, .. } => id.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(filler_ids, ids, "占位 FR 与 FC 一一同 id 配对");
}

#[test]
fn normalize_keeps_matched_pairs_and_thought_signature() {
    // 完整配对（含 thought_signature 与 annotations）：原样不动；幂等：二次调用返回 0。
    let mut contents = vec![
        content("user", vec![text_part("q")]),
        content(
            "model",
            vec![Part::FunctionCall {
                name: "shell".into(),
                args: serde_json::json!({"command": "ls"}),
                id: Some("c1".into()),
                thought_signature: Some("sig".into()),
            }],
        ),
        content(
            "function",
            vec![Part::FunctionResponse {
                function_response: FunctionResponseData::new("shell", serde_json::json!({})),
                id: Some("c1".into()),
                annotations: Some(serde_json::json!({"x": 1})),
            }],
        ),
    ];
    let first = normalize_function_pairs(&mut contents);
    assert_eq!(first, 0, "完整配对零改动");
    assert_eq!(contents.len(), 3);
    match &contents[1].parts[0] {
        Part::FunctionCall {
            thought_signature, ..
        } => assert_eq!(thought_signature.as_deref(), Some("sig"), "签名原样保留"),
        other => panic!("{other:?}"),
    }
    assert_eq!(fr_of(&contents[2]).len(), 1);
    let second = normalize_function_pairs(&mut contents);
    assert_eq!(second, 0, "幂等：二次调用零改动");
}

#[test]
fn normalize_multi_call_insert_order() {
    // 同消息三个孤立 FC：占位 FR 按原 FC 顺序逐一配对（插入后序正确）。
    let mut contents = vec![content(
        "model",
        vec![
            fc(Some("a"), "t1"),
            fc(Some("b"), "t2"),
            fc(Some("c"), "t3"),
        ],
    )];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 3);
    assert_eq!(contents.len(), 2, "三个占位合入新 function 消息");
    let fr_ids: Vec<Option<String>> = contents[1]
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::FunctionResponse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fr_ids,
        vec![Some("a".into()), Some("b".into()), Some("c".into())],
        "占位序 == 原 FC 序"
    );
}

#[test]
fn normalize_counts_all_change_kinds() {
    // 混合场景：1 孤立 FR 删 part + 1 删空消息 + 2 孤立 FC 补占位 = 4。
    let mut contents = vec![
        content("user", vec![text_part("q")]),
        content(
            "model",
            vec![fc(Some("c1"), "shell"), fc(Some("c2"), "grep")],
        ),
        content("function", vec![fr(Some("orphan"), "other")]), // 孤立 FR（part 删 1 + 消息删空 1）
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 4, "三类改动求和口径");
    assert_eq!(contents.len(), 3, "user/model/占位 FR 消息");
}

#[test]
fn normalize_repairs_model_role_fr_host_to_function_without_changing_pairing_count() {
    // 模拟 resume supersede 后：宿主 role 仍是 "model" 但 part 已是真实 FR（id 配对完整）
    let mut contents = vec![
        content("user", vec![text_part("执行")]),
        content("model", vec![fc(Some("c-resume"), "shell")]),
        content("model", vec![fr(Some("c-resume"), "shell")]),
    ];
    let changed = normalize_function_pairs(&mut contents);
    assert_eq!(changed, 0, "配对已齐不改配对计数（角色归一不计入 changed）");
    assert_eq!(
        contents[2].role, "function",
        "FR 宿主 role 必须规范化为 function"
    );
}
