//! 原子写与 tool-results 落盘保真测试（全部临时目录，绝不写仓库源码树）。
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, Toolset};
use serde_json::{Value, json};
use tools::{
    OutputGovernor, ToolResultStore, ToolResultsToolset, atomic_write, atomic_write_async,
};
use util::redact::Redactor;

struct StubCtx {
    content: adk_core::Content,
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
        "sess-tool-results"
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
        "call-tr"
    }
    fn actions(&self) -> adk_core::EventActions {
        adk_core::EventActions::default()
    }
    fn set_actions(&self, _a: adk_core::EventActions) {}
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}

fn ctx() -> Arc<dyn ToolContext> {
    Arc::new(StubCtx {
        content: adk_core::Content::new("user"),
    })
}

fn count_result_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_none_or(|ext| ext != "adktmp"))
                .count()
        })
        .unwrap_or(0)
}

fn assert_no_tmp_leftover(root: &Path) {
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            assert!(
                !p.to_string_lossy().contains("adktmp"),
                "不得残留临时文件: {}",
                p.display()
            );
            if p.is_dir() {
                assert_no_tmp_leftover(&p);
            }
        }
    }
}

#[tokio::test]
async fn atomic_write_concurrent_and_overwrite_no_residue() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let target = dir.path().join("shared.txt");
    std::fs::write(
        &target,
        "old-long-content-that-must-not-leave-trailing-bytes-000000",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // 同时 8 个并发写者写不同内容 → 最终文件必须是某一个完整 payload，无拼接/半写/残临时文件
    let mut handles = Vec::new();
    for i in 0..8u32 {
        let t = target.clone();
        handles.push(tokio::spawn(async move {
            let payload = format!("writer-{i}-start|{}|writer-{i}-end", "PAYLOAD".repeat(200));
            atomic_write_async(&t, payload.as_bytes())
                .await
                .unwrap_or_else(|e| panic!("并发原子写失败: {e}"));
        }));
    }
    for h in handles {
        h.await.unwrap_or_else(|e| panic!("join: {e}"));
    }
    let final_s = std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("读目标失败: {e}"));
    assert!(
        (0..8u32).any(|i| final_s.starts_with(&format!("writer-{i}-start|"))
            && final_s.ends_with(&format!("|writer-{i}-end"))),
        "最终内容必须完整等于某一写者 payload，实际长度 {}: {final_s:?}",
        final_s.len()
    );
    assert_no_tmp_leftover(dir.path());

    // 覆盖更短内容不留尾部残字节
    atomic_write(&target, b"short").unwrap_or_else(|e| panic!("覆盖写失败: {e}"));
    assert_eq!(
        std::fs::read_to_string(&target).unwrap_or_default(),
        "short"
    );

    // 目标被同进程读句柄持有打开时仍可替换（Windows FILE_SHARE_DELETE 共享删除语义回归锁）
    let open_handle = std::fs::File::open(&target).unwrap_or_else(|e| panic!("打开读句柄: {e}"));
    tools::atomic_write(&target, b"replaced-while-open")
        .unwrap_or_else(|e| panic!("目标打开期间替换失败: {e}"));
    drop(open_handle);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap_or_default(),
        "replaced-while-open"
    );
    assert_no_tmp_leftover(dir.path());
}

#[tokio::test]
async fn large_text_persisted_whole_with_session_isolation_and_receipt() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let gov = Arc::new(OutputGovernor::new(64 * 1024, Redactor::new()));
    // 阈值设 200 字符便于快速构造超限；max_save_bytes 充足
    let store = ToolResultStore::new(ws.path().to_path_buf(), gov).with_limits(
        200,
        16 * 1024 * 1024,
        50,
        64 * 1024 * 1024,
    );

    let full = format!(
        "HEAD\n{}\nTAIL-KEEP-ME-12345",
        "line-内容-abcdef\n".repeat(100)
    );
    let g = store
        .govern_text("session-A", "shell-stdout", &full, "txt")
        .await;
    assert!(g.truncated, "超 200 字符应截断");
    assert!(g.saved_path.is_some());
    assert!(g.saved_bytes.is_some());

    let rel = g.saved_path.clone().unwrap_or_default();
    assert!(!rel.starts_with('/'), "saved_path 为工作区相对路径: {rel}");
    assert!(
        rel.contains(".tool-results/") && rel.contains("session-A"),
        "按 session 隔离子目录: {rel}"
    );
    assert!(g.text.contains(&rel), "行内文本含补读路径提示: {}", g.text);
    assert!(g.text.ends_with(']'), "行内附补读提示");

    // 直接经 read_file 同口径（工作区根 + 相对路径）读回：内容与完整原文一致（含尾标）
    let via_read_file = std::fs::read_to_string(ws.path().join(&rel))
        .unwrap_or_else(|e| panic!("经工作区相对路径读回失败: {e}"));
    assert!(
        via_read_file.contains("TAIL-KEEP-ME-12345"),
        "落盘文件含完整尾部"
    );
    assert_eq!(
        g.saved_bytes,
        Some(via_read_file.len()),
        "saved_bytes = 落盘文件实际字节数"
    );

    // 另一 session 落不同目录
    let g_b = store
        .govern_text("session-B", "mcp-out", &full, "txt")
        .await;
    let rel_b = g_b.saved_path.unwrap_or_default();
    assert!(rel_b.contains(".tool-results/") && rel_b.contains("session-B"));
    assert_ne!(rel, rel_b, "不同 session 不共享目录、同内容不互相覆盖");

    // 小文本不截断不落盘
    let small = store
        .govern_text("session-A", "small", "short ok", "txt")
        .await;
    assert!(!small.truncated && small.saved_path.is_none());
    assert_eq!(small.text, "short ok");
}

#[tokio::test]
async fn save_cap_failure_and_dir_block_fallback_to_pure_truncation() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let gov = Arc::new(OutputGovernor::new(64 * 1024, Redactor::new()));

    // 1) 单文件保存上限：超上限不落盘、纯截断
    let capped =
        ToolResultStore::new(ws.path().to_path_buf(), gov.clone()).with_limits(100, 50, 10, 4096);
    let raw = "x".repeat(1000);
    let g = capped.govern_text("s1", "cap", &raw, "txt").await;
    assert!(g.truncated && g.saved_path.is_none() && g.saved_bytes.is_none());
    assert!(g.text.ends_with("...[truncated]") && !g.text.contains(".tool-results"));
    assert_eq!(count_result_files(&capped.session_dir("s1")), 0);

    // 2) 落盘 IO 失败（base_dir 位置被同名普通文件挡住，create_dir_all 必败）→ 纯截断不 panic
    let blocker_parent = ws.path().join("blocked");
    std::fs::create_dir_all(&blocker_parent).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(blocker_parent.join("not-a-dir"), b"file").unwrap_or_else(|e| panic!("{e}"));
    let blocked = ToolResultStore::new_at(
        blocker_parent.join("not-a-dir").join(".tool-results"),
        ws.path().to_path_buf(),
        gov,
    )
    .with_limits(100, 1024 * 1024, 10, 4096);
    let g2 = blocked.govern_text("s1", "io-fail", &raw, "txt").await;
    assert!(g2.truncated && g2.saved_path.is_none() && g2.saved_bytes.is_none());
    assert!(
        g2.text.ends_with("...[truncated]"),
        "IO 失败回退纯截断: {}",
        g2.text
    );
}

#[tokio::test]
async fn retention_caps_file_count_and_skips_in_flight_tmp_files() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let gov = Arc::new(OutputGovernor::new(64 * 1024, Redactor::new()));
    let store = ToolResultStore::new(ws.path().to_path_buf(), gov).with_limits(
        50,
        1024 * 1024,
        3,
        1024 * 1024,
    );
    let sdir = store.session_dir("s-ret");
    std::fs::create_dir_all(&sdir).unwrap_or_else(|e| panic!("{e}"));
    // 模拟并发在途临时文件（mtime=现在）：淘汰绝不能删它
    let inflight = sdir.join(".tool-res.inflight.adktmp");
    std::fs::write(&inflight, b"partial").unwrap_or_else(|e| panic!("{e}"));

    for i in 0..6u32 {
        store
            .save_text(
                "s-ret",
                &format!("r{i}"),
                "txt",
                &format!("payload-{i}-{}", "z".repeat(100)),
            )
            .await
            .unwrap_or_else(|| panic!("第 {i} 次保存不应失败"));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(inflight.exists(), "在途 .adktmp 临时文件不得被淘汰删除");
    assert_eq!(
        count_result_files(&sdir),
        3,
        "文件数淘汰压到上限 3: 实际 {}",
        count_result_files(&sdir)
    );
    // 最新的一份 r5 保留、最旧 r0 淘汰
    let remaining: Vec<String> = std::fs::read_dir(&sdir)
        .unwrap_or_else(|e| panic!("{e}"))
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("r"))
        .collect();
    assert!(
        remaining.iter().any(|n| n.starts_with("r5-")),
        "最新保留: {remaining:?}"
    );
    assert!(
        !remaining.iter().any(|n| n.starts_with("r0-")),
        "最旧淘汰: {remaining:?}"
    );
}

struct BigMcpTool {
    name: &'static str,
    value: Value,
}

#[async_trait::async_trait]
impl Tool for BigMcpTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "fake mcp tool"
    }
    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({"type": "object", "properties": {"q": {"type": "string"}}}))
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(self.value.clone())
    }
}

#[tokio::test]
async fn unified_wrapper_persists_mcp_strings_and_structured_and_skips_shell() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let gov = Arc::new(OutputGovernor::new(64 * 1024, Redactor::new()));
    let store = ToolResultStore::new(ws.path().to_path_buf(), gov).with_limits(
        300,
        16 * 1024 * 1024,
        50,
        64 * 1024 * 1024,
    );

    // MCP 文本 output：大 JSON 字符串
    let mcp_text = format!(
        "MCP-START\n{}\nMCP-END-MARKER",
        "数据行 payload row\n".repeat(800)
    );
    let mut reg = tools::ToolRegistry::new().with_name("mcp-tools");
    reg.register(Arc::new(BigMcpTool {
        name: "mcp__docs__search",
        value: json!({ "output": mcp_text }),
    }));
    let huge_rows: Vec<Value> = (0..2000)
        .map(|i| json!({"id": i, "val": "x".repeat(30)}))
        .collect();
    reg.register(Arc::new(BigMcpTool {
        name: "mcp__docs__table",
        value: json!({ "output": { "rows": huge_rows } }),
    }));
    let mut sh_reg = tools::ToolRegistry::new().with_name("builtin");
    sh_reg.register(Arc::new(BigMcpTool {
        name: "shell",
        value: json!({ "stdout": "y".repeat(5000), "exitCode": 0 }),
    }));

    let wrapped = ToolResultsToolset::new(Arc::new(reg), store.clone());
    let tools_list = wrapped
        .tools(ctx() as Arc<dyn adk_core::ReadonlyContext>)
        .await
        .unwrap_or_else(|e| panic!("tools: {e}"));

    let mcp_t = tools_list
        .iter()
        .find(|t| t.name() == "mcp__docs__search")
        .unwrap_or_else(|| panic!("find mcp search"));
    assert!(
        mcp_t.parameters_schema().is_some(),
        "声明 parameters schema 透传不丢"
    );
    let out = mcp_t
        .execute(ctx(), json!({"q": "x"}))
        .await
        .unwrap_or_else(|e| panic!("exec: {e}"));
    assert_eq!(out["truncated"], json!(true));
    let saved_path = out["saved_path"].as_str().unwrap_or_default();
    assert!(!saved_path.is_empty(), "MCP 回执带 saved_path: {out}");
    assert!(out["saved_bytes"].as_u64().unwrap_or(0) > 5000);
    assert!(
        out["output"]
            .as_str()
            .unwrap_or_default()
            .contains("MCP-START")
    );
    let on_disk = std::fs::read_to_string(ws.path().join(saved_path))
        .unwrap_or_else(|e| panic!("读 saved_path 失败: {e}"));
    assert!(
        on_disk.contains("MCP-END-MARKER"),
        "MCP 落盘文件保真含完整尾部"
    );

    // 结构化 output 巨包 → 整包 JSON 落盘回执
    let t_table = tools_list
        .iter()
        .find(|t| t.name() == "mcp__docs__table")
        .unwrap_or_else(|| panic!("find table"));
    let out_t = t_table
        .execute(ctx(), json!({}))
        .await
        .unwrap_or_else(|e| panic!("exec: {e}"));
    assert_eq!(
        out_t["truncated"],
        json!(true),
        "结构化巨包回执 truncated: {out_t}"
    );
    let sp = out_t["saved_path"].as_str().unwrap_or_default();
    assert!(sp.ends_with(".json"));
    let disk_json = std::fs::read_to_string(ws.path().join(sp)).unwrap_or_default();
    assert!(
        disk_json.len() > 50_000,
        "落盘 JSON 为完整大结果而非行内截断片段: {}",
        disk_json.len()
    );

    // shell 不经包装层二次处理（保护 exitCode/timedOut 与 stdout 结构）
    let sh_wrapped = ToolResultsToolset::new(Arc::new(sh_reg), store);
    let sh_tools = sh_wrapped
        .tools(ctx() as Arc<dyn adk_core::ReadonlyContext>)
        .await
        .unwrap_or_else(|e| panic!("tools: {e}"));
    let sh_out = sh_tools[0]
        .execute(ctx(), json!({}))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(sh_out["exitCode"], json!(0), "shell 输出不被包装层改形");
    assert_eq!(sh_out.get("saved_path"), None, "shell 跳过包装层重复落盘");
}

#[tokio::test]
async fn retention_caps_total_bytes_as_well_as_count() {
    let ws = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let gov = Arc::new(OutputGovernor::new(64 * 1024, Redactor::new()));
    // max_files 放宽到 100、max_total_bytes 限 350 → 每条约 120 字节只能容 ≤2~3 份
    let store =
        ToolResultStore::new(ws.path().to_path_buf(), gov).with_limits(50, 1024 * 1024, 100, 350);
    for i in 0..5u32 {
        store
            .save_text(
                "s-bytes",
                &format!("b{i}"),
                "txt",
                &format!("{i}-{}", "q".repeat(110)),
            )
            .await
            .unwrap_or_else(|| panic!("save {i}"));
        tokio::time::sleep(Duration::from_millis(12)).await;
    }
    let sdir = store.session_dir("s-bytes");
    let total: u64 = std::fs::read_dir(&sdir)
        .unwrap_or_else(|e| panic!("{e}"))
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    assert!(total <= 350, "总字节必须压到上限 350 内: 实际 {total}");
}
