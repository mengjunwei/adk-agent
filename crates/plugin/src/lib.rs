//! 插件域（上传安装 / 多格式发现 / 启停联动 / 卸载硬删级联）：
//! discovery（五格式 manifest + 根级 SKILL.md 纯技能包发现）/ mcp（MCP 配置解析与
//! slug 归一校验）/ service（安装编排与运行时挂接）/ store（plugins 表访问）。
pub mod discovery;
pub mod mcp;
pub mod service;
pub mod store;

pub use service::{InstalledMcpInfo, PluginArchiveInput, PluginInstallOutcome, PluginService};
