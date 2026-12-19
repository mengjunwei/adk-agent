//! skills 表实体（agentskills.io 规范 skill 体系——DB 单一事实源，本地物化文件
//! 只是运行时供给缓存）。content 列存 `.md` 全文；description/tags/allowed_tools/
//! refs/trigger_only/version 为 frontmatter 解析冗余列（列表/回读免重复解析）。
//! UNIQUE(team_id, slug) 单活跃版本（组织与权限基座 spec §2.2；框架 SkillIndex 按 name 去重，更新即覆盖）；
//! **无 hash 列**——运行时内容 hash 由框架按内容现算（内容寻址 id），行更新后
//! 物化文件重写 hash 自然更新，零漂移面。soft_delete=None：启停由 enabled 布尔
//! soft_delete=None：启停由 enabled 布尔
//! 管理（mcp_servers 同款）。id/tenant_id 为 sea-orm `Uuid` 强类型——SQLite 无
//! 原生 UUID 存储以 TEXT 落库（sea-orm 转换层归一），Rust 侧强类型与库内 TEXT
//! 两层口径并存属框架惯例（查询过滤/写入均经 sea-orm，业务面无裸字符串操作）。
use db_core::TenantScoped;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "skills")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// = frontmatter name，[a-z0-9-]{1,64}（框架 validate_skill_name 校验，
    /// 即物化路径安全边界）
    #[sea_orm(column_type = "String(StringLen::N(64))")]
    pub slug: String,
    /// 显示名（中文名称批：列表主列展示，slug 小字辅助；创建必填，存量回填=slug）
    #[sea_orm(column_type = "String(StringLen::N(256))", default_value = "")]
    pub display_name: String,
    /// frontmatter version（可空）
    #[sea_orm(column_type = "String(StringLen::N(128))", nullable)]
    pub version: Option<String>,
    /// frontmatter 必填 description（解析冗余列）
    #[sea_orm(column_type = "String(StringLen::N(1024))")]
    pub description: String,
    /// 解析冗余 JSON 列（恒有值——空数组序列化为 `[]`，无 nullable 面）
    #[sea_orm(column_type = "JsonBinary")]
    pub tags: Json,
    #[sea_orm(column_type = "JsonBinary")]
    pub allowed_tools: Json,
    #[sea_orm(column_type = "JsonBinary")]
    pub refs: Json,
    /// true = 仅显式调用（frontmatter trigger 透传）
    pub trigger_only: bool,
    /// `.md` 全文（DB 单一事实源；管理操作同步写物化目录，启动对账 DB 权威）
    #[sea_orm(column_type = "Text")]
    pub content: String,
    /// 内置保护：builtin=true 拒删/拒禁用（V1 无内置数据但语义先行）
    pub builtin: bool,
    /// 启停开关：禁用删物化文件、表行保留（管理面历史不丢）
    pub enabled: bool,
    /// 所属团队（FK→teams，迁移建）——资源归属域，组织与权限基座 spec §2.2
    pub team_id: Uuid,
    /// 1 团队 / 2 私有（取值见 `crate::sessions::VISIBILITY_*`；资源默认团队可见）
    pub visibility: i16,
    /// 属主（FK→users，迁移建）：对本行有全部权利（修改 / 删除 / 共享）
    pub owner_user_id: Uuid,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl TenantScoped for Entity {
    fn tenant_column() -> Column {
        Column::TenantId
    }
    fn soft_delete_column() -> Option<Column> {
        None // 启用态由 enabled 布尔管理，无软删
    }
}
