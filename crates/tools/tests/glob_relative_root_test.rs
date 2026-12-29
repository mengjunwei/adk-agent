//! glob_files/grep_files 相对 root 形态回归哨兵（O-2 次生缺陷根治锁定）：
//! 生产 tool_workspace_root 曾为相对形态 `./data/workspace`（服务 cwd=仓库根），
//! Windows 下 Path::components 开头带 CurDir 组件而 glob crate 返回的遍历路径
//! 不带——词法 strip_prefix 逐组件比对失配，glob/grep 全部命中被静默丢弃
//! （真机复现 glob_count=2 stripped=0，模型误判「工作区是空的」；既有 code_test
//! 用 tempdir 绝对路径测不出）。修复=tool_workspace_root canonicalize 绝对化
//! + relativize 双形态（词法失配走 canonical 兜底）。
//!
//! 本测试独立进程切 cwd 到临时目录，以生产同款**相对形态** root 跑真工具——
//! root 形态若被改回相对，或 relativize 兜底被移除，此处翻红。
#![cfg(windows)]

use std::sync::Arc;

#[tokio::test]
async fn glob_and_grep_survive_relative_root() {
    // （clippy await-holding 修正：原 CWD_LOCK std MutexGuard 跨 await——本测试
    // 是独立测试文件的单 tokio 任务（cwd 全程独占），std 锁防不住 async 竞争
    // 且再无并发消费方——移除，cwd 互斥语义由测试进程独立性承担）
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let prev = std::env::current_dir().unwrap_or_else(|e| panic!("cwd: {e}"));
    std::env::set_current_dir(dir.path()).unwrap_or_else(|e| panic!("chdir: {e}"));

    // tool_workspace_root 修复前同款：相对形态 ./data/workspace
    let root = std::path::Path::new("./data").join("workspace");
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(root.join("hello.py"), "print(1)\n").unwrap_or_else(|e| panic!("write: {e}"));

    let tools = tools::builtin::code_tools(
        root.to_path_buf(),
        Arc::new(tools::builtin::FileLocks::default()),
        Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util::redact::Redactor::new(),
        )),
        None,
    );
    let ctx: Arc<dyn adk_core::ToolContext> = Arc::new(StubCtx {});

    let glob = tools
        .iter()
        .find(|t| t.name() == "glob_files")
        .unwrap_or_else(|| panic!("缺少 glob_files"))
        .clone();
    let out = glob
        .execute(ctx.clone(), serde_json::json!({"pattern": "**/*"}))
        .await
        .unwrap_or_else(|e| panic!("glob 执行失败：{} {}", e.code, e.message));
    let s = out.to_string();
    assert!(s.contains("hello.py"), "相对 root 下 glob 必须命中：{s}");

    let grep = tools
        .iter()
        .find(|t| t.name() == "grep_files")
        .unwrap_or_else(|| panic!("缺少 grep_files"))
        .clone();
    let out = grep
        .execute(
            ctx,
            serde_json::json!({"pattern": "print", "glob": "**/*.py"}),
        )
        .await
        .unwrap_or_else(|e| panic!("grep 执行失败：{} {}", e.code, e.message));
    let s = out.to_string();
    assert!(s.contains("hello.py"), "相对 root 下 grep 必须命中：{s}");

    std::env::set_current_dir(prev).unwrap_or_else(|e| panic!("restore: {e}"));
}

/// 最小 ToolContext stub（与 code_test StubCtx 同款手法——独立进程内联避免跨
/// 测试文件复用）。
struct StubCtx;

impl Default for StubCtx {
    fn default() -> Self {
        Self
    }
}

impl adk_core::ReadonlyContext for StubCtx {
    fn invocation_id(&self) -> &str {
        "inv-glob-rel"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "00000000-0000-0000-0000-000000000001"
    }
    fn app_name(&self) -> &str {
        "00000000-0000-0000-0000-000000000002"
    }
    fn session_id(&self) -> &str {
        "00000000-0000-0000-0000-000000000003"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        static C: std::sync::OnceLock<adk_core::Content> = std::sync::OnceLock::new();
        C.get_or_init(|| adk_core::Content::new("user"))
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for StubCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl adk_core::ToolContext for StubCtx {
    fn function_call_id(&self) -> &str {
        "call-glob-rel-1"
    }
    fn actions(&self) -> adk_core::EventActions {
        adk_core::EventActions::default()
    }
    fn set_actions(&self, _a: adk_core::EventActions) {}
    async fn search_memory(&self, _q: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(vec![])
    }
}
