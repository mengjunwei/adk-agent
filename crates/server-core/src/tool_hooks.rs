//! 工具生命周期钩子（借鉴 harness §7.22）：管理员配置的 shell 命令在工具调用
//! 前后执行（审计/护栏脚本）。语义：
//! - `pre_tool`：工具执行前跑；`fail_closed=true` 且命令失败/超时 → **阻断工具**
//!   （护栏语义）；否则失败只记 warn；
//! - `post_tool`：工具执行后跑，恒观察（不阻断——工具已执行，命令失败仅记 warn）；
//! - `match` glob：工具名过滤（缺省/`*` 全量、`prefix*` 前缀、精确名）。
//! 命令走平台 shell（cmd /C / sh -c），超时强杀；钩子自身输出只进 tracing（不进
//! 模型上下文）。配置面：`[[hooks.rules]]`（config crate HooksSection）。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{AdkError, ErrorCategory, ErrorComponent, Tool, ToolContext, Toolset};
use config::HookSpecConfig;
use serde_json::Value;

use crate::forward_tool_surface;

/// 工具名 glob 匹配（仅支持 `*` 后缀通配与精确名；缺省 = 全量）。
fn glob_match(glob: Option<&str>, name: &str) -> bool {
    match glob.map(str::trim) {
        None | Some("") | Some("*") => true,
        Some(g) => match g.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == g,
        },
    }
}

/// 执行单条钩子命令（平台 shell；超时强杀——kill_on_drop 收树）。Ok = 退出码 0。
async fn run_hook(cmd: &str, timeout: Duration) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(cmd);
        c
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    command.kill_on_drop(true);
    match tokio::time::timeout(timeout, command.status()).await {
        Err(_) => Err(format!("超时（{}s）被终止", timeout.as_secs())),
        Ok(Err(e)) => Err(format!("启动失败：{e}")),
        Ok(Ok(st)) if st.success() => Ok(()),
        Ok(Ok(st)) => Err(format!("退出码 {}", st.code().unwrap_or(-1))),
    }
}

/// 带钩子的工具装饰：装配期按工具名预筛钩子，执行时先 pre 后 post。
pub struct HookedTool {
    inner: Arc<dyn Tool>,
    /// 命中本工具名的 pre_tool 钩子（装配期预筛）。
    pre: Vec<HookSpecConfig>,
    /// 命中本工具名的 post_tool 钩子。
    post: Vec<HookSpecConfig>,
}

#[async_trait::async_trait]
impl Tool for HookedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    forward_tool_surface!();

    async fn execute(
        &self,
        ctx: Arc<dyn ToolContext>,
        args: Value,
    ) -> adk_core::Result<Value> {
        for h in &self.pre {
            match run_hook(&h.command, Duration::from_secs(h.timeout_sec.max(1))).await {
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(tool = %self.inner.name(), error = %e, "pre_tool 钩子失败");
                    if h.fail_closed {
                        return Err(AdkError::new(
                            ErrorComponent::Tool,
                            ErrorCategory::Unavailable,
                            "tool.hook_blocked",
                            format!("前置检查未通过，工具执行被拦截：{e}"),
                        ));
                    }
                }
            }
        }
        let out = self.inner.execute(ctx, args).await;
        // post 钩子恒观察（工具已执行/失败均已成事实，命令失败不改变结果）
        for h in &self.post {
            if let Err(e) = run_hook(&h.command, Duration::from_secs(h.timeout_sec.max(1))).await {
                tracing::warn!(tool = %self.inner.name(), error = %e, "post_tool 钩子失败（仅记录）");
            }
        }
        out
    }
}

/// 钩子装饰 Toolset：枚举内层工具时按名册包 HookedTool。
pub struct HookedToolset {
    inner: Arc<dyn Toolset>,
    rules: Arc<Vec<HookSpecConfig>>,
}

impl HookedToolset {
    pub fn new(inner: Arc<dyn Toolset>, rules: Vec<HookSpecConfig>) -> Self {
        Self {
            inner,
            rules: Arc::new(rules),
        }
    }
}

#[async_trait::async_trait]
impl Toolset for HookedToolset {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| {
                let name = t.name();
                let pre = self
                    .rules
                    .iter()
                    .filter(|r| r.event == "pre_tool" && glob_match(r.match_glob.as_deref(), name))
                    .cloned()
                    .collect();
                let post = self
                    .rules
                    .iter()
                    .filter(|r| r.event == "post_tool" && glob_match(r.match_glob.as_deref(), name))
                    .cloned()
                    .collect();
                Arc::new(HookedTool {
                    inner: t,
                    pre,
                    post,
                }) as Arc<dyn Tool>
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct StubTool(&'static str, Arc<AtomicBool>);

    #[async_trait::async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "stub"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            self.1.store(true, Ordering::SeqCst);
            Ok(serde_json::json!({ "ok": true }))
        }
    }

    struct StubCtx {
        content: adk_core::Content,
        actions: Mutex<adk_core::EventActions>,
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
            "call-hook"
        }
        fn actions(&self) -> adk_core::EventActions {
            self.actions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }
        fn set_actions(&self, a: adk_core::EventActions) {
            *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = a;
        }
        async fn search_memory(
            &self,
            _q: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(vec![])
        }
    }

    fn ctx() -> Arc<dyn ToolContext> {
        Arc::new(StubCtx {
            content: adk_core::Content::new("user").with_text("hi"),
            actions: Mutex::new(adk_core::EventActions::default()),
        })
    }

    /// 标记命令：往 path 写一行。注意双引号经 cmd /C + argv 转义会被打碎
    ///（echo x>"path" 形态实测 ERROR_INVALID_NAME）——Windows 用 PowerShell
    /// 单引号路径（空格安全且无双引号），Unix 用单引号重定向。
    fn marker_cmd(path: &std::path::Path) -> String {
        #[cfg(windows)]
        {
            format!(
                "powershell -NoProfile -Command Set-Content -Path '{}' -Value x",
                path.display()
            )
        }
        #[cfg(not(windows))]
        {
            format!("echo x > '{}'", path.display())
        }
    }

    fn spec(event: &str, command: String, fail_closed: bool) -> HookSpecConfig {
        HookSpecConfig {
            event: event.into(),
            command,
            match_glob: None,
            timeout_sec: 10,
            fail_closed,
        }
    }

    #[tokio::test]
    async fn pre_and_post_hooks_fire_around_tool() {
        let dir = std::env::temp_dir().join(format!("adk-hooks-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
        let pre = dir.join("pre.txt");
        let post = dir.join("post.txt");
        let fired = Arc::new(AtomicBool::new(false));
        let tool = HookedTool {
            inner: Arc::new(StubTool("stub-tool", fired.clone())),
            pre: vec![spec("pre_tool", marker_cmd(&pre), false)],
            post: vec![spec("post_tool", marker_cmd(&post), false)],
        };
        let out = tool.execute(ctx(), serde_json::json!({})).await;
        assert!(out.is_ok(), "钩子不阻断时工具照常执行：{:?}", out.err());
        assert!(fired.load(Ordering::SeqCst), "工具须被执行");
        assert!(pre.is_file(), "pre 钩子须执行");
        assert!(post.is_file(), "post 钩子须执行");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fail_closed_pre_hook_blocks_tool() {
        let fired = Arc::new(AtomicBool::new(false));
        let tool = HookedTool {
            inner: Arc::new(StubTool("stub-tool", fired.clone())),
            pre: vec![spec("pre_tool", "exit 3".into(), true)],
            post: vec![],
        };
        let err = tool
            .execute(ctx(), serde_json::json!({}))
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("拦截"), "fail_closed 须阻断：{err}");
        assert!(!fired.load(Ordering::SeqCst), "被拦截时工具不得执行");
    }

    #[tokio::test]
    async fn failing_hook_without_fail_closed_is_observed_only() {
        let fired = Arc::new(AtomicBool::new(false));
        let tool = HookedTool {
            inner: Arc::new(StubTool("stub-tool", fired.clone())),
            pre: vec![spec("pre_tool", "exit 3".into(), false)],
            post: vec![spec("post_tool", "exit 4".into(), true)], // post 恒不阻断
        };
        let out = tool.execute(ctx(), serde_json::json!({})).await;
        assert!(out.is_ok(), "fail_closed=false 与 post 失败不得阻断：{:?}", out.err());
        assert!(fired.load(Ordering::SeqCst), "工具须照常执行");
    }

    #[test]
    fn glob_match_rules() {
        assert!(glob_match(None, "any_tool"));
        assert!(glob_match(Some("*"), "any_tool"));
        assert!(glob_match(Some("shell"), "shell"));
        assert!(glob_match(Some("browser_*"), "browser_click"));
        assert!(!glob_match(Some("browser_*"), "shell"));
        assert!(!glob_match(Some("shell"), "shellx"));
    }
}
