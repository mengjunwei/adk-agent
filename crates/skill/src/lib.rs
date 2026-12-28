//! skill 域（二期第五域，agentskills.io 规范 skill 体系）：平台管理面 + 本地物化
//! 供给 + SkillToolset 渐进披露挂载。**内核零新建**——adk-skill 3.0.0（crates.io
//! 锁定源码为唯一 API 权威）提供目录发现、Markdown+YAML frontmatter 解析、内容
//! hash 索引、加权词法选择、`SkillToolset` 渐进披露工具集（L1 list_skills /
//! L2 load_skill / L3 load_skill_resource，激活后 allowed-tools 业务工具浮现，
//! 路径穿越防护内建）；**平台面只做四件事**：DB 单一事实源存储 + 管理 API
//!（CRUD/启停）+ 本地物化供给（DB→文件目录，供框架文件系读取）+ 工具注册表
//! 适配（`adk_core::ToolRegistry` 平台实现，供激活期解析 allowed-tools）。
//!
//! ============ 范围裁剪（V1 做 / 不做） ============
//!
//! | 项 | 裁定 | 依据 |
//! |---|---|---|
//! | skill 格式定义 | **不自造**——agentskills.io 规范（SKILL.md + YAML frontmatter），与 Claude Code 生态同构 | best-practices §5"社区现成 skill 大概率直接能吃" |
//! | skill 存储/注册/启停 | **平台做**——skills 表 + 管理 API + 启停（enabled） | 任务定位"平台只做平台面" |
//! | skill 运行时（发现/解析/选择/渐进披露） | **框架做**——adk-skill 3.0.0 全集，平台零自研注入内核 | best-practices 决策点："先用内置 feature 跑通，缓存命中率不达标再升级自建（约 1500 行）" |
//! | skill 安装形态 | **单 .md 文本**（REST body 直传）+ **压缩包 zip/tar.gz 上传安装**（SKILL.md + references/scripts/assets 全目录物化，magic 识别 + Zip Slip/symlink/大小与数量硬边界） | agentskills 目录规范，框架 L3 load_skill_resource 直接可读包内资源 |
//! | skill 同名多版本 | **不做**——单活跃版本，更新即覆盖 | SkillIndex 按 name 去重无多版本语义（锁定源码 index.rs:126-147）；UNIQUE(tenant_id, slug) |
//! | skill 探测端点 | **不设独立 probe**——create/update 即解析校验（frontmatter 格式 + name 规则 + 上限），错误 422 出口 | 与 mcp probe（网络连通性）性质不同，无需独立端点 |
//! | plugin 插件包格式 | **零交付**——不自造统一包格式；未来吃现成生态时再兼容 Claude Code plugin.json | best-practices §149 权威拍板 |
//! | adk-runner `plugins` feature | **不开**——EnhancedPlugin 管线经 adk-agent `enhanced-plugins` feature 消费（item193 retry-reflect 反思注入挂点，skill 域自身零依赖） | best-practices §7 表格裁定 + item193 采纳批注记 |
//! | adk-skill `vertex-skill-registry` feature | **不开**——Google Vertex 云绑定只读客户端 | 与平台多租户自托管形态不符 |
//! | `ContextCoordinator` 三段管线 | **V1 不接**——SkillToolset 已覆盖选择+校验+绑定闭环 | 同构能力，避免双入口 |
//! | slash commands | **不做**——wire + 前端解析约定，随前端批次 | best-practices §5 明确切割 |
//! | 参照实现 skills_catalog.md 三段式注入 | **不做**——catalog 常驻前缀方案挂账（缓存命中率需求出现再评估） | best-practices 决策点 + §180 |
//! | 前端管理页 | **不做**——管理 API 保留（D6 同款） | 设计文档 §4.1 MCP 行先例 |
//!
//! ============ 存储裁定 ============
//!
//! | 数据 | 落点 | 依据 |
//! |---|---|---|
//! | skill 元数据 + `.md` 全文 | 业务库新表 `skills`（Task 1 迁移；db-entities 实体 + sea-orm——管理面域跟随 mcp_servers 形态） | 管理面 CRUD/审计/租户隔离需求；mcp_servers 先例 |
//! | 运行时供给文件 | 本地物化目录 `{data}/skills/{team_id}/{skill_uuid}/SKILL.md` 及包内资源（UUID 目录，管理操作同步写 + 启动对账） | SkillToolset L3 资源读取是 fs::read（progressive.rs:341）；cluster 多节点经 DB 对账收敛 |
//! | 选择策略/激活状态/激活 provenance | 不落平台表——SelectionPolicy 平台 config 固定默认；激活状态走框架 session state（`skill:active:{agent}`） | 框架内建（progressive.rs:34/:515），平台零自研 |
//!
//! **DB 是唯一事实源，文件系统只是运行时供给缓存**：`skills` 表存 `.md` 全文
//!（TEXT）+ frontmatter 解析冗余列，管理 API 写库即写物化目录（同步落盘，
//! install 即生效）；服务启动时对账（DB 行 → 物化文件缺失重写/多余清理——DB
//! 权威）。单活跃版本：UNIQUE(tenant_id, slug)，V1 更新即覆盖。**无 hash 列**：
//! 运行时 hash 由框架按内容现算（内容寻址 id），零漂移面。
//!
//! ============ 分域边界（与 mcp / agent / goal 的不重叠） ============
//!
//! | 通道 | 归属 | 本计划约束 |
//! |---|---|---|
//! | 外部工具供给（MCP server） | mcp 域（McpRegistry/CombinedToolset member） | 零改动；skill 的 allowed-tools **解析** V1 只覆盖平台静态工具面（§风险 2 偏差预案） |
//! | 工具执行治理（确认门/审计/策略） | tools governed path（框架 Toolset 组装既有链） | load_skill/load_skill_resource/list_skills 是普通 Tool——治理自动生效，零新增治理代码 |
//! | 提示词注入（prompt caching 敏感） | 框架 SkillToolset::process_llm_request（渐进披露指令） | 平台不写注入内核；static_instruction 缓存纪律不受影响 |
//! | 会话激活状态 | adk session state（DbSessionService 经框架接口读写） | 零平台表；执行期核实平台 SessionService 实现对 state 写的兼容（§风险 4） |
//!
//! ============ 模块布局 ============
//!
//! store.rs（实体访问薄层 + 行↔frontmatter 映射，T2）→ admin.rs（SkillAdminService
//! 五件套 + 物化写穿 + reconcile 对账，T2）→ error.rs（SkillError → AppError 映射，
//! T2）→ registry.rs（PlatformToolRegistry 装配期快照适配，T3）→ runtime.rs
//!（tenant SkillIndex 装载 + build_skill_toolset 组装，T3）。

mod admin;
mod error;
mod registry;
mod runtime;
mod store;

/// 压缩包安全解压与原子目录换入共享层（原 archive-install crate，item 170 期 2
/// 整体并入——skill/plugin 上传安装共用；plugin 经既有横向边经本模块取用，零新边）。
pub mod archive_install;

/// skill 渐进披露指令块构造（容量面板 skills 桶测量面）：装配段以
/// `SkillToolset::process_llm_request` 同参调用测得注入文本字符数，经
/// AgentDeps.skill_prompt_chars 传入 agent 分解测量——agent crate 不依赖
/// adk-skill，本 re-export 是唯一透传通道。
pub use adk_skill::build_skill_system_instruction;
pub use admin::{
    SkillAdminService, SkillArchiveInstall, SkillDirInstall, SkillInput, SkillPatch,
    locate_skill_root, to_dto,
};
/// 构造签名透传面（`SkillAdminService::new` 的 cfg 参数类型）——re-export 使
/// 消费方（Task 4 http-api / Task 5 server-core）与装配签名自洽。
pub use config::SkillSection;
/// 平台静态工具面快照注册表（装配期快照形态裁定见模块头注）。
pub use registry::PlatformToolRegistry;
/// tenant 索引装载 + 渐进披露工具集组装（Task 5 装配段入口）。
pub use runtime::{
    build_skill_toolset, build_skill_toolset_with_enabled, load_whitelisted_skill_index,
};
