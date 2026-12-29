//! code 五件套行为测试（临时目录，不触网）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext};
use tools::OutputGovernor;
use tools::builtin::{FileLocks, code_tools};
use util::redact::Redactor;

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
        None,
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
    // CJK 长文形态（真机 05:47 tool.internal 复现面：中文 markdown 报告）
    let long_md = format!(
        "# AI 调研报告

{}

## 结论
- 模型能力持续提升",
        "人工智能领域近期进展显著。".repeat(200)
    );
    let out2 = w
        .execute(
            Arc::new(StubCtx::new()) as Arc<dyn ToolContext>,
            serde_json::json!({"path": "live-cjk.md", "content": long_md}),
        )
        .await;
    if let Err(e) = out2 {
        panic!("CJK 长文写入失败: {:?} | {}", e.code, e.message);
    }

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

/// 真机回归（流程测试 05:47 write_file tool.internal 复现锁）：对真实
/// %TEMP%\adk-agent-workspace（短路径名形态）执行与线上一致的写入调用。
#[tokio::test]
async fn write_file_against_real_workspace_root() {
    let root = std::env::temp_dir().join("adk-agent-workspace");
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    let w = match find(&tools, "write_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    let out = w
        .execute(
            ctx,
            serde_json::json!({"path": "live-verify.md", "content": "LIVE-OK"}),
        )
        .await;
    match out {
        Ok(v) => assert!(
            v.to_string().contains("LIVE-OK") || !v.to_string().is_empty(),
            "成功返回: {v}"
        ),
        Err(e) => panic!("真机形态写入失败: {:?} | {}", e.code, e.message),
    }
}

/// 描述面路由锁（Claude Code Write/Edit 工具口径借鉴）：改既有文件走 edit_file、
/// 整文件覆写与新建按需、已知确切原文直接改——路由纪律住工具描述，不进系统提示。
#[test]
fn write_and_edit_descriptions_route_between_tools() {
    let tools = tools_under(&std::env::temp_dir());
    let desc_of = |name: &str| {
        find(&tools, name)
            .unwrap_or_else(|| panic!("缺少工具 {name}"))
            .description()
            .to_string()
    };
    for (name, anchor) in [
        ("write_file", "Prefer edit_file"),
        ("write_file", "only when the request requires it"),
        ("edit_file", "without re-reading the file"),
        ("edit_file", "does not match exactly once"),
    ] {
        let desc = desc_of(name);
        assert!(desc.contains(anchor), "{name} 描述缺锚点 {anchor}：{desc}");
    }
}

/// 参数 schema 下发锁（真机 tool.internal 根治）：模型侧工具声明必须带参数定义——
/// FunctionTool::parameters_schema 默认 None 时模型无从得知参数名，实测 GLM 经
/// cc-switch 发起空参数调用（DB meta args={}），write_file 空 path 写工作区根目录
/// 落 os error 5 → tool.internal。五件套声明面全部补齐（with_parameters_schema）。
#[test]
fn code_tools_declare_parameters_schema() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    for name in [
        "read_file",
        "write_file",
        "edit_file",
        "glob_files",
        "grep_files",
    ] {
        let t = find(&tools, name).unwrap_or_else(|| panic!("缺少工具 {name}"));
        let schema = t
            .parameters_schema()
            .unwrap_or_else(|| panic!("{name} 缺参数 schema（模型将发空调用）"));
        let obj = schema
            .as_object()
            .unwrap_or_else(|| panic!("schema 是对象"));
        assert_eq!(
            obj.get("type").and_then(|v| v.as_str()),
            Some("object"),
            "{name}"
        );
        assert!(obj.contains_key("properties"), "{name} 缺 properties");
    }
    // write_file 必填面：path/content 都在 required（ArgumentCheck 据此拒绝空调用）
    let w = find(&tools, "write_file").unwrap_or_else(|| panic!("缺少工具 write_file"));
    let required = w
        .parameters_schema()
        .unwrap_or_else(|| panic!("write_file 缺参数 schema"))
        .get("required")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        required.contains(&serde_json::json!("path")),
        "path 必填：{required:?}"
    );
    assert!(
        required.contains(&serde_json::json!("content")),
        "content 必填：{required:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 空参数调用拒绝锁（真机 GLM 空参形态回归）：ArgumentCheck 对缺 required 字段
/// 的调用返回 tool.invalid_arguments（violations 明细回给模型纠正）——工具闭包
/// 不再执行，写根目录炸弹在执行前拆掉。
#[tokio::test]
async fn write_file_rejects_empty_arguments_with_invalid_input() {
    let root = std::env::temp_dir().join(format!("adk-bt-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let tools = tools_under(&root);
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());
    let w = match find(&tools, "write_file") {
        Some(t) => t.clone(),
        None => panic!("缺少工具"),
    };
    // 真机形态：模型空调用（meta args={}）
    let err = match w.execute(ctx.clone(), serde_json::json!({})).await {
        Err(e) => e,
        Ok(_) => panic!("空参数必须被 ArgumentCheck 拒绝"),
    };
    assert_eq!(err.code, "tool.invalid_arguments", "拒绝码：{}", err.code);
    assert!(
        err.message.contains("path"),
        "violations 应点名缺失的 path：{}",
        err.message
    );
    // 闭包内兜底：绕过 schema（手工构造）直接以空 path 命中闭包也不得写根目录
    let mut bad = serde_json::json!({ "path": "" });
    if let Some(obj) = bad.as_object_mut() {
        obj.insert("content".into(), serde_json::json!("x"));
    }
    // ArgumentCheck 已在严格模式拒空 path（required 判非缺失字符串不拒空串）——
    // 空串 path 由闭包内防御拦截
    let err2 = match w.execute(ctx, bad).await {
        Err(e) => e,
        Ok(_) => panic!("空串 path 必须被闭包防御拒绝"),
    };
    assert_eq!(
        err2.code, "tool.invalid_arguments",
        "空串 path 走闭包防御（input_err）：{} ({})",
        err2.code, err2.message
    );
    // 工作区根目录不得被写入为文件（os error 5 根治面：根仍是目录）
    assert!(root.is_dir(), "工作区根必须仍是目录");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn write_and_edit_file_atomic_overwrite_no_temp_residue() {
    // ⑤ write_file/edit_file 原子落盘：覆盖短内容无尾残、并发多写者每次完整、零 .adktmp 残留
    let root =
        std::env::temp_dir().join(format!("adk-atomic-code-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("{e}"));
    let tools = code_tools(
        root.clone(),
        Arc::new(FileLocks::new()),
        Arc::new(OutputGovernor::new(4096, Redactor::new())),
        None,
    );
    let w = find(&tools, "write_file").unwrap_or_else(|| panic!("write_file"));
    let e = find(&tools, "edit_file").unwrap_or_else(|| panic!("edit_file"));
    let ctx: Arc<dyn ToolContext> = Arc::new(StubCtx::new());

    let big = format!(
        "START\n{}\nEND-V1",
        "  indented line with spaces\n".repeat(3000)
    );
    w.execute(
        ctx.clone(),
        serde_json::json!({"path": "notes/a.txt", "content": big}),
    )
    .await
    .unwrap_or_else(|err| panic!("初始 write_file: {err:?}"));

    // 并发 8 个 write_file 覆写同一文件（工具 FileLocks 串行 + 锁内原子 rename）
    let mut handles = Vec::new();
    for i in 0..8u32 {
        let w = w.clone();
        let ctx = ctx.clone();
        handles.push(tokio::spawn(async move {
            let body = format!(
                "writer-{i}-BEGIN\n{}\nwriter-{i}-END",
                "body-line\n".repeat(500)
            );
            w.execute(
                ctx,
                serde_json::json!({"path": "notes/a.txt", "content": body}),
            )
            .await
            .unwrap_or_else(|err| panic!("并发 write_file: {err:?}"));
        }));
    }
    for h in handles {
        h.await.unwrap_or_else(|err| panic!("join: {err}"));
    }
    let final_txt = std::fs::read_to_string(root.join("notes/a.txt")).unwrap_or_default();
    assert!(
        (0..8u32).any(|i| final_txt.starts_with(&format!("writer-{i}-BEGIN"))
            && final_txt.ends_with(&format!("writer-{i}-END"))),
        "最终文件必须是完整一次写入内容: 长度 {}",
        final_txt.len()
    );

    // edit_file 原子替换：old 恰命中一次 → 新内容完整落盘
    let first_line = final_txt.lines().next().unwrap_or_default().to_string();
    e.execute(
        ctx,
        serde_json::json!({"path": "notes/a.txt", "old": first_line, "new": "EDITED-UNIQUE-LINE"}),
    )
    .await
    .unwrap_or_else(|err| panic!("edit_file: {err:?}"));
    let edited = std::fs::read_to_string(root.join("notes/a.txt")).unwrap_or_default();
    assert!(
        edited.starts_with("EDITED-UNIQUE-LINE\n"),
        "首行已被原子替换: {edited:?}"
    );
    assert_eq!(
        edited.len(),
        final_txt.len() - first_line.len() + "EDITED-UNIQUE-LINE".len(),
        "仅目标行长度差"
    );

    // 目录内除 a.txt 外无任何临时文件残留
    let leftovers: Vec<_> = std::fs::read_dir(root.join("notes"))
        .unwrap_or_else(|err| panic!("{err}"))
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        leftovers,
        vec!["a.txt".to_string()],
        "目录只留目标文件: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
