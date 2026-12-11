//! LoopGuard 循环守卫测试（借鉴 harness §7.13）：3 连同指纹/6 冗余即终止回合；
//! 窗口滑动后旧的重复不误伤；变体调用原样放行（HistoryProcessor 错误语义 =
//! 「An error ends the turn with that error」）。
use std::sync::Arc;

use adk_core::{Content, Part};
use agent::loop_guard::LoopGuard;

struct FakeCtx {
    content: Content,
}

impl adk_core::ReadonlyContext for FakeCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "a"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for FakeCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

fn ctx() -> Arc<dyn adk_core::CallbackContext> {
    Arc::new(FakeCtx {
        content: Content::new("user").with_text("hi"),
    })
}

/// 带 FunctionCall 的模型内容（args 决定指纹——同名同参才算「同」）。
fn call(name: &str, cmd: &str) -> Content {
    let mut c = Content::new("model");
    c.parts.push(Part::FunctionCall {
        name: name.into(),
        args: serde_json::json!({ "command": cmd }),
        id: Some(format!("call-{cmd}")),
        thought_signature: None,
    });
    c
}

#[tokio::test]
async fn stops_repeated_identical_calls() {
    let mut history = vec![Content::new("user").with_text("go")];
    for i in 0..3 {
        history.push(call("shell", &format!("echo x{i}"))); // 不同参 → 不连同
    }
    for _ in 0..4 {
        history.push(call("shell", "echo same"));
    } // 4 连同（同名同参）
    let p = LoopGuard::default().into_processor();
    let err = match p(ctx(), history).await {
        Ok(_) => panic!("4 连同必须终止回合"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("重复操作"),
        "错误须用人话说明重复操作：{err}"
    );
    assert!(
        !err.to_string().contains("identical"),
        "不得出现计数黑话：{err}"
    );
}

#[tokio::test]
async fn passes_varied_calls_unchanged() {
    let history = vec![
        Content::new("user").with_text("go"),
        call("shell", "echo a"),
        call("web_fetch", "https://example.com"),
        call("shell", "echo b"),
    ];
    let p = LoopGuard::default().into_processor();
    let out = p(ctx(), history.clone()).await.unwrap_or_else(|e| {
        panic!("变体调用不得误伤：{e}");
    });
    assert_eq!(out.len(), history.len(), "放行时历史原样返回");
}

#[tokio::test]
async fn window_slides_past_old_repeats() {
    // 4 连同在最前 + 17 个变体 = 21 条；窗口 20 掉头一条后连同段只剩 3（<4）→ 放行
    let mut history = vec![Content::new("user").with_text("go")];
    for _ in 0..4 {
        history.push(call("shell", "echo same"));
    }
    for i in 0..17 {
        history.push(call("shell", &format!("echo v{i}")));
    }
    let p = LoopGuard::default().into_processor();
    match p(ctx(), history).await {
        Ok(_) => {}
        Err(e) => panic!("窗口外的旧重复不得误伤：{e}"),
    }
}

#[tokio::test]
async fn same_name_different_args_is_not_identical() {
    // 同名不同参不构成「同」（指纹含规范参数）——3 次 shell 各不相同放行
    let history = vec![
        Content::new("user").with_text("go"),
        call("shell", "echo 1"),
        call("shell", "echo 2"),
        call("shell", "echo 3"),
    ];
    let p = LoopGuard::default().into_processor();
    match p(ctx(), history).await {
        Ok(_) => {}
        Err(e) => panic!("同名不同参不得判同：{e}"),
    }
}

#[tokio::test]
async fn repeated_pattern_loop_reports_redundant_branch() {
    // A B 模式重复 6 轮（12 调用）：无连同重复（identical=1）但 detect_loops 记
    // 10 wasted——真机实录形态（放宽后阈值 10）；消息走冗余分支措辞
    let mut history = vec![Content::new("user").with_text("go")];
    for _ in 0..6 {
        history.push(call("shell", "ping"));
        history.push(call("web_fetch", "https://e.com"));
    }
    let p = LoopGuard::default().into_processor();
    let err = match p(ctx(), history).await {
        Ok(_) => panic!("重复模式循环必须终止回合"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("重复操作"), "人话措辞：{msg}");
    assert!(!msg.contains("redundant"), "不得出现计数黑话：{msg}");
}
