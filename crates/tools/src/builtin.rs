//! 内置工具集（设计 §1.2 内核层 builtin-tools）：code 五件套 + shell + screenshot
//! + ask_user + env_probe，全部 adk_tool::FunctionTool 实现。
//!
//! 沙箱与截屏能力经窄 trait 注入（ShellExecutor / ScreenCapturer），实现方在 L3。
pub mod ask_user;
pub mod code;
pub mod context;
mod err;
pub mod locks;
pub mod probe;
pub mod shell;
pub mod todos;
pub mod web_fetch;

#[cfg(feature = "screenshot")]
pub mod screen;

pub use ask_user::ask_user_tool;
pub use code::{code_tools, unified_diff};
pub use context::{WindowProvider, context_usage_tool};
pub use locks::FileLocks;
pub use probe::env_probe_tool;
pub use shell::{ShellExecutor, ShellOutput, shell_tool, shell_tool_with_results};
pub use web_fetch::{RedirectHop, WebFetchArgs, WebFetchOutput, WebFetcher, web_fetch_tool};

#[cfg(feature = "screenshot")]
pub use screen::{
    CaptureOutput, SCREENSHOT_MAX_SIDE, ScreenCapturer, screenshot_tool, strip_inline_images,
};

use std::path::PathBuf;
use std::sync::Arc;

use crate::{ApprovalStore, OutputGovernor, ToolRegistry};

/// builtin-tools 的装配配置（L4 serve 注入实际执行器）。
pub struct BuiltinConfig {
    pub root: PathBuf,
    pub governor: Arc<OutputGovernor>,
    pub shell: Option<Arc<dyn ShellExecutor>>,
    /// web_fetch 抓取执行器：Some 时注册 web_fetch 工具（服务端进程直抓公网
    /// URL → markdown → 小模型按 prompt 回答；SSRF 门与审批在实现方/包装层）。
    /// None = 域配置关闭，工具缺席。
    pub web_fetch: Option<Arc<dyn WebFetcher>>,
    /// 当前默认模型窗口提供者：Some 时注册 get_context_remaining 自查工具
    ///（serve 侧随模型解析更新；None=不注册，工具查询层不报错只缺席）。
    pub context_window_of: Option<WindowProvider>,
    /// usage 种子键（get_context_remaining measured 口径数据源）：装配侧传
    /// agent crate `window.rs USAGE_SEED_KEY`——本 crate 不依赖 agent，键值
    /// 经参数单一事实源传递（session state 键，pump 出口持久化 provider
    /// token 总量；种子缺席时工具自动退字符估算并标注 source=estimated）。
    pub usage_seed_key: &'static str,
    #[cfg(feature = "screenshot")]
    pub capturer: Option<Arc<dyn ScreenCapturer>>,
    /// 审批等待表挂点（C2 修复）：ask_user 挂确认事件时自行登记等待表——REST
    /// approve/ask-answer 回填的寻址事实源。None = 审批域缺席（ask_user 降级为
    /// 仅挂事件 actions 的形态）。
    pub approvals: Option<Arc<dyn ApprovalStore>>,
    /// 会话级大工具结果落盘 store（Some 时 shell 超阈值结果先落盘再截断回执）。
    pub tool_results: Option<crate::ToolResultStore>,
    /// 会话工作区根解析器（item229 P1 worktree 基座·五注入点之一）：Some 时文件
    /// 五件套每调用按会话解析到自己的 worktree 真根；None/未解析回落固定根
    /// `root`（legacy 全局根，既有行为）。相对解析/绝对拒绝语义零变化。
    pub root_resolver: Option<Arc<dyn crate::SessionRootResolver>>,
}

/// 一次装配全部内置工具。
pub fn build_registry(cfg: BuiltinConfig) -> ToolRegistry {
    let mut reg = ToolRegistry::new().with_name("builtin");
    for t in code_tools(
        cfg.root,
        Arc::new(FileLocks::new()),
        cfg.governor.clone(),
        cfg.root_resolver,
    ) {
        reg.register(t);
    }
    if let Some(exec) = cfg.shell {
        reg.register(shell_tool_with_results(
            exec,
            cfg.governor.clone(),
            cfg.tool_results,
        ));
    }
    if let Some(fetcher) = cfg.web_fetch {
        reg.register(web_fetch_tool(fetcher, cfg.governor.clone()));
    }
    #[cfg(feature = "screenshot")]
    if let Some(cap) = cfg.capturer {
        reg.register(screenshot_tool(cap));
    }
    // chars_per_token=3 与压缩推荐档一致（best-practices §3.2）
    if let Some(window_of) = cfg.context_window_of {
        reg.register(context_usage_tool(window_of, 3, cfg.usage_seed_key));
    }
    reg.register(ask_user_tool(cfg.approvals));
    reg.register(env_probe_tool());
    // todo 清单（长任务计划/进度）：状态经 state_delta 落 session（事件重放持久化）
    reg.register(todos::write_todos_tool());
    reg.register(todos::update_todo_tool());
    reg
}
