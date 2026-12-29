//! shell 工具：执行器接口反转（L3 sandbox 注入），本层不做任何逃逸控制。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use util::AppResult;

use crate::{OutputGovernor, ToolResultStore};

/// 执行输出。
#[derive(Debug, Clone)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub timed_out: bool,
}

/// 沙箱执行器（L3 `approval::sandbox` 实现；接口反转同 audit/审批）。
#[async_trait::async_trait]
pub trait ShellExecutor: Send + Sync {
    async fn exec(
        &self,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
    ) -> AppResult<ShellOutput>;

    /// 会话感知执行面（四档审批扩展）：`session_id` 供实现方按会话审批策略选择
    /// 执行形态（full_access 档 shell 沙箱卸除直执；其余档与缺省实现走 `exec`
    /// 全程沙箱）。策略判定在实现方逐调用现读——mid-run 改档下一调用即生效。
    /// 缺省实现忽略会话（恒 `exec`）——测试桩与非感知执行器零改动。
    async fn exec_for(
        &self,
        session_id: Option<&str>,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let _ = session_id;
        self.exec(command, cwd, timeout).await
    }
}

/// shell 单次执行时长硬上限（秒，item229 D2 修复）：调用方 `timeout_sec` 在上限内
/// 必须生效——框架层 tool_timeout 背板（native kernel/goal 装配链）与本常量单源，
/// 背板必须 ≥ 本上限，否则超上限的 timeout_sec 会被背板提前杀死（「上限无视」病）。
pub const SHELL_TIMEOUT_MAX_SECS: u64 = 600;

/// shell 工具参数（command 必填——schema 缺席时模型发空调用，空命令直达
/// 三层裁决 Ask 挂起，与 write_file 空 path 炸弹同源，见 code.rs 参数 schema 段注）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct ShellArgs {
    /// Shell command to execute inside the sandbox.
    pub command: String,
    /// Working directory inside the workspace root (relative or absolute inside
    /// it; default: the workspace root). Paths outside the workspace are rejected.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Per-call timeout in seconds (default: 60; hard cap 600).
    #[serde(default)]
    pub timeout_sec: Option<u64>,
}

pub fn shell_tool(
    executor: Arc<dyn ShellExecutor>,
    governor: Arc<OutputGovernor>,
) -> Arc<dyn Tool> {
    shell_tool_with_results(executor, governor, None)
}

/// shell 工具（带可选会话级 tool-results 落盘 store）：Some 时超阈值 stdout/stderr
/// 先经共享 `ToolResultStore` 完整脱敏落盘（截断前全文）并附 truncated/saved_path/
/// saved_bytes 回执；None 时保持原 OutputGovernor 纯截断行为。
pub fn shell_tool_with_results(
    executor: Arc<dyn ShellExecutor>,
    governor: Arc<OutputGovernor>,
    results: Option<ToolResultStore>,
) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "shell",
            // 跨工具路由住描述面：联网抓取走 web_fetch（沙箱内 curl 的 TLS 栈有
            // 缺陷，勿引导模型撞墙）——通用纪律在系统提示，工具自述在此。
            // 对标 CC Bash（docs/prompts-comparison-2026-12-12.md G10）：专用工具
            // 优先路由清单 + 超时默认 + cwd 口径，全部对真行为校准
            "Execute a shell command inside the sandbox (requires approval). \
IMPORTANT: avoid using this for file reading/searching/editing — prefer the dedicated \
tools instead, they give the user a much better experience: read_file (NOT cat/head/tail), \
glob_files (NOT find/dir), grep_files (NOT grep/rg/select-string), write_file/edit_file \
(NOT echo/sed redirection). For fetching public web content use `web_fetch` instead of \
curl/wget. Runs with cwd at the workspace root unless `cwd` is given (cwd must stay \
inside the workspace root; paths outside it are rejected); times out after \
60 seconds unless `timeout_sec` is set.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let executor = executor.clone();
                let governor = governor.clone();
                let results = results.clone();
                async move {
                    let command = args
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    // 空命令输入缺失提前拦（登记项：原直达执行层报 tool.shell.failed
                    // + Unavailable——"服务不可用"语义失真）。对齐 err.rs 口径：
                    // tool.invalid_arguments + InvalidInput，模型可自纠重发；
                    // executor 侧同款守卫保留（防御纵深，非本错误码唯一承载点）
                    if command.trim().is_empty() {
                        return Err(crate::builtin::err::input_err(
                            "shell 命令为空（模型侧参数缺失）",
                        ));
                    }
                    let cwd = args
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    // timeout_sec 语义尊重（item229 D2 修复）：调用方值在上限内
                    // 原样生效，超上限钳到硬上限（缺省 60 不变）
                    let timeout = Duration::from_secs(
                        args.get("timeout_sec")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(60)
                            .min(crate::builtin::shell::SHELL_TIMEOUT_MAX_SECS),
                    );
                    let out = executor
                        // 会话感知执行面：实现方按会话档位选形态（full_access 直执；
                        // 其余档/缺省恒沙箱）——本层不解析策略，档位语义留 L3 单源
                        .exec_for(Some(ctx.session_id()), command, cwd.as_deref(), timeout)
                        .await
                        .map_err(|e| match &e {
                            // cwd 越界 / 参数非法 → InvalidInput 友好回执（模型可自纠改
                            // cwd 重发），而非误报 Unavailable「服务不可用」
                            util::AppError::Invalid(_) => {
                                crate::builtin::err::input_err(e.to_string())
                            }
                            _ => adk_core::AdkError::new(
                                adk_core::ErrorComponent::Tool,
                                adk_core::ErrorCategory::Unavailable,
                                "tool.shell.failed",
                                e.to_string(),
                            ),
                        })?;
                    if let Some(store) = results {
                        let session_id = ctx.session_id().to_string();
                        let sg = store
                            .govern_text(&session_id, "shell-stdout", &out.stdout, "txt")
                            .await;
                        let eg = store
                            .govern_text(&session_id, "shell-stderr", &out.stderr, "txt")
                            .await;
                        let mut v = json!({
                            "stdout": sg.text,
                            "stderr": eg.text,
                            "exitCode": out.exit_code,
                            "timedOut": out.timed_out,
                            "truncated": sg.truncated || eg.truncated,
                        });
                        // saved_path/saved_bytes：主 stdout 落盘优先，stdout 未落盘而
                        // stderr 落盘时指向 stderr 完整文件（两流行内亦各带自身指路提示）
                        let (p, b) = match (sg.saved_path, sg.saved_bytes) {
                            (Some(p), Some(b)) => (Some(p), Some(b)),
                            _ => match (eg.saved_path, eg.saved_bytes) {
                                (Some(p), Some(b)) => (Some(p), Some(b)),
                                _ => (None, None),
                            },
                        };
                        if let (Some(p), Some(b)) = (p, b)
                            && let Some(obj) = v.as_object_mut()
                        {
                            obj.insert("saved_path".into(), json!(p));
                            obj.insert("saved_bytes".into(), json!(b));
                        }
                        Ok(v)
                    } else {
                        Ok(json!({
                            "stdout": governor.govern(&out.stdout),
                            "stderr": governor.govern(&out.stderr),
                            "exitCode": out.exit_code,
                            "timedOut": out.timed_out,
                        }))
                    }
                }
            },
        )
        .with_effect(ToolEffect::NonIdempotent)
        .with_parameters_schema::<ShellArgs>(),
    )
}
