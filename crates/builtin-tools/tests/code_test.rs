//! code 五件套行为测试（临时目录，不触网）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext};
use builtin_tools::{FileLocks, code_tools};
use tools::OutputGovernor;
use util_redact::Redactor;

/// 简易 ToolContext 测试替身（形态同 crates/tools/tests/registry_test.rs）。
struct StubCtx {
    content: adk_core::Content,
}

impl StubCtx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for StubCtx {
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
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
}
#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}
#[async_trait::async_trait]
impl ToolContext for StubCtx {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> adk_core::EventActions {
        adk_core::EventActions::default()
    }
    fn set_actions(&self, _a: adk_core::EventActions) {}
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

fn tools_under(root: &std::path::Path) -> Vec<Arc<dyn Tool>> {
    code_tools(
        root.to_path_buf(),
        Arc::new(FileLocks::new()),
        Arc::new(OutputGovernor::new(4096, Redactor::new())),
    )
}

fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> Option<&'a Arc<dyn Tool>> {
    tools.iter().find(|t| t.name() == name)
}

#[tokio::test]
async fn write_read_edit_roundtrip_with_diff() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());

    let w = match find(&tools, "write_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = w
        .execute(
            ctx.clone(),
            serde_json::json!({"path": "a.txt", "content": "hello"}),
        )
        .await;
    assert!(out.is_ok(), "写入成功：{:?}", out.err());

    let r = match find(&tools, "read_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let got = r
        .execute(ctx.clone(), serde_json::json!({"path": "a.txt"}))
        .await;
    let text = got.map(|v| v.to_string()).unwrap_or_default();
    assert!(text.contains("hello"), "读回内容一致：{text}");

    let e = match find(&tools, "edit_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = e
        .execute(
            ctx.clone(),
            serde_json::json!({"path": "a.txt", "old": "hello", "new": "world"}),
        )
        .await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(
        rendered.contains("-hello") || rendered.contains("+world"),
        "返回 unified diff：{rendered}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn path_escape_is_rejected() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    let r = match find(&tools, "read_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = r
        .execute(ctx, serde_json::json!({"path": "../../etc/passwd"}))
        .await;
    assert!(out.is_err(), "root 外路径必须拒绝");
    let _ = std::fs::remove_dir_all(&root);
}

/// root 外相邻目录放置带独有标记的"受害者"文件，断言 grep/glob 经 `..` 穿越不外泄。
#[tokio::test]
async fn grep_and_glob_do_not_leak_content_outside_root() {
    let uid = uuid::Uuid::now_v7().simple().to_string();
    let root = std::env::temp_dir().join(format!("adk-bt-{uid}"));
    std::fs::create_dir_all(&root).ok();
    let outside = std::env::temp_dir().join(format!("adk-bt-out-{uid}"));
    std::fs::create_dir_all(&outside).ok();
    std::fs::write(outside.join("victim.txt"), "OUTSIDEMARK42").ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    // glob 子模式含 `..` 组件：走真实目录遍历把遍历引到 root 外
    let sub = format!("../adk-bt-out-{uid}/*.txt");

    let q = match find(&tools, "grep_files") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = q
        .execute(
            ctx.clone(),
            serde_json::json!({"pattern": "OUTSIDEMARK42", "glob": sub}),
        )
        .await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(
        !rendered.contains("OUTSIDEMARK42"),
        "grep 不得返回 root 外文件内容：{rendered}"
    );

    let g = match find(&tools, "glob_files") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = g.execute(ctx, serde_json::json!({"pattern": sub})).await;
    let rendered = out.map(|v| v.to_string()).unwrap_or_default();
    assert!(
        !rendered.contains("victim.txt"),
        "glob 不得列出 root 外文件：{rendered}"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// 绝对路径形态 rel 必须拒绝：Path::join 遇盘符/根组件会整体替换 root。
#[tokio::test]
async fn write_file_rejects_absolute_path_escape() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    let w = match find(&tools, "write_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    // 通用构造：temp_dir 拼接后，Windows 产生盘符绝对形态（C:\...），Unix 产生根绝对形态（/tmp/...）
    let evil = std::env::temp_dir()
        .join("adk-bt-evil-target")
        .to_string_lossy()
        .to_string();
    let out = w
        .execute(
            ctx.clone(),
            serde_json::json!({"path": evil, "content": "pwn"}),
        )
        .await;
    assert!(out.is_err(), "绝对路径形态必须拒绝：{:?}", out.ok());
    #[cfg(windows)]
    {
        // 盘符无根（drive-relative）形态：is_absolute 为假但 join 仍整体替换 root
        let out = w
            .execute(
                ctx.clone(),
                serde_json::json!({"path": "C:adk-evil.txt", "content": "pwn"}),
            )
            .await;
        assert!(out.is_err(), "drive-relative 形态必须拒绝：{:?}", out.ok());
        // UNC 形态（纯词法拒绝，不触网络）
        let out = w
            .execute(
                ctx.clone(),
                serde_json::json!({"path": "\\\\server\\share\\x", "content": "pwn"}),
            )
            .await;
        assert!(out.is_err(), "UNC 形态必须拒绝：{:?}", out.ok());
    }
    #[cfg(not(windows))]
    {
        let out = w
            .execute(
                ctx,
                serde_json::json!({"path": "/etc/adk-evil", "content": "pwn"}),
            )
            .await;
        assert!(out.is_err(), "根绝对形态必须拒绝：{:?}", out.ok());
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn glob_and_grep_find_content() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(root.join("sub")).ok();
    std::fs::write(root.join("sub/x.rs"), "fn main() { /* TODO */ }").ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());

    let g = match find(&tools, "glob_files") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = g
        .execute(ctx.clone(), serde_json::json!({"pattern": "**/*.rs"}))
        .await
        .unwrap_or(serde_json::json!([]));
    assert!(out.to_string().contains("x.rs"), "glob 命中：{out}");

    let q = match find(&tools, "grep_files") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = q
        .execute(
            ctx,
            serde_json::json!({"pattern": "TODO", "glob": "**/*.rs"}),
        )
        .await
        .unwrap_or(serde_json::json!([]));
    assert!(out.to_string().contains("TODO"), "grep 命中：{out}");
    let _ = std::fs::remove_dir_all(&root);
}
