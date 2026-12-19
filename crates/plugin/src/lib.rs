//! 插件系统（QA-DEF-P3-PLUGIN，owner 三项定案：plugin:skill namespaced 命名/
//! {data_dir}/plugins/ 挂载点/插件级启停先行）：对齐 cortex 形状——
//! discovery（五格式 manifest 发现）/ store（元数据 CRUD）/ service（安装/
//! 运行时能力装配）三件套。**能力不物化**：skills 与 MCP 配置原地读取。
pub mod discovery;
pub mod service;
pub use service::{InstallOutcome, PluginService};
pub mod store;
