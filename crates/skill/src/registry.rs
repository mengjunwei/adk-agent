//! PlatformToolRegistry：`adk_core::ToolRegistry` 的平台实现——**装配期快照**形态。
//!
//! ============ 快照形态裁定 ============
//!
//! `adk_core::ToolRegistry::resolve(name)` 是**同步**签名（tool.rs:849），而
//! mcp 动态工具的运行时枚举面 `Toolset::tools(ctx)` 带 ctx **异步**——动态面
//! 在同步 resolve 点不可得。因此 V1 采取装配期快照：构造时传入
//! `HashMap<String, Arc<dyn Tool>>`（平台静态工具面在装配期可全量枚举），
//! resolve/available_tools 均查快照，零运行时 IO。
//!
//! **快照采集边界**（Task 5 装配段职责）：快照由 server-core 装配段从既有
//! 平台静态工具构造处采集传入（crates/tools::ToolRegistry 聚合的静态工具面）；
//! board/subagent 的 runtime_toolsets 工具与 mcp 动态工具**不进快照**——
//! skill 的 allowed-tools 解析 V1 只覆盖核心静态工具面。本模块不为此改动
//! crates/tools（枚举面归装配段任务）。
//!
//! **Permissive 联动**：mcp 动态工具不在快照 → 声明 mcp 工具名的 skill 在
//! Strict 校验下会被整体拒绝激活。因此 build_skill_toolset（runtime.rs）
//! 以 ValidationMode::Permissive 构造 SkillToolset——声明快照外工具的 skill
//! 可激活、未知工具静默省略 + tracing 留痕（框架 resolve_business_tools 行为）。
//! 升级路径：Strict + 动态注册表（异步 resolve 桥）留后续批次。
use std::collections::HashMap;
use std::sync::Arc;

use adk_core::{Tool, ToolRegistry};

/// 平台静态工具面快照注册表：resolve 查快照 + available_tools 排序列键。
pub struct PlatformToolRegistry {
    snapshot: HashMap<String, Arc<dyn Tool>>,
}

impl PlatformToolRegistry {
    /// 以装配期采集的快照构造（工具名 → 实例）。
    pub fn new(snapshot: HashMap<String, Arc<dyn Tool>>) -> Self {
        Self { snapshot }
    }
}

impl ToolRegistry for PlatformToolRegistry {
    fn resolve(&self, tool_name: &str) -> Option<Arc<dyn Tool>> {
        self.snapshot.get(tool_name).cloned()
    }

    fn available_tools(&self) -> Vec<String> {
        let mut names: Vec<String> = self.snapshot.keys().cloned().collect();
        names.sort();
        names
    }
}
