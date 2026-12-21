//! 初始迁移：设计 §2.2 全部 23 张表 + 索引 + FK + CHECK + 分区（规范 1-13 逐条落）。
//! 分区（规范 10，仅 cluster 后端）：
//! - MySQL：普通表建好后 ALTER ... PARTITION BY（session_events KEY(session_id) ×16；
//!   audit_logs RANGE COLUMNS(created_at) p_init/p_max，月度滚动由 singleton 维护任务
//!   REORGANIZE PARTITION 扩展）
//! - PG：分区表无法 ALTER 生成——session_events/audit_logs 用原生 DDL 建
//!   PARTITION BY HASH(session_id) ×16 与 PARTITION BY RANGE(created_at) + DEFAULT 分区
//! - SQLite：普通表（单机无分区诉求）
use sea_orm::DatabaseBackend;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        // 建表顺序按 FK 依赖拓扑排序：tenants → users → 身份/权限域 → 模型域 → 工具安全域 →
        // 集群域 → sessions → attachments（文件域依赖 sessions）；被引用方必先于引用方创建
        manager.exec_stmt(create_tenants()).await?;
        manager.exec_stmt(create_users()).await?;
        manager.exec_stmt(create_user_identities()).await?;
        manager.exec_stmt(create_api_tokens()).await?;
        manager.exec_stmt(create_org_units()).await?;
        manager.exec_stmt(create_org_unit_members()).await?;
        manager.exec_stmt(create_roles()).await?;
        manager.exec_stmt(create_role_permissions()).await?;
        manager.exec_stmt(create_user_roles()).await?;
        manager.exec_stmt(create_perm_items()).await?;
        manager.exec_stmt(create_grants()).await?;
        manager.exec_stmt(create_llm_providers()).await?;
        manager.exec_stmt(create_llm_models()).await?;
        manager.exec_stmt(create_mcp_servers()).await?;
        manager.exec_stmt(create_approval_rules(backend)).await?;
        manager.exec_stmt(create_shell_rules()).await?;
        manager.exec_stmt(create_nodes()).await?;
        manager.exec_stmt(create_session_assignments()).await?;
        manager.exec_stmt(create_leases()).await?;
        manager.exec_stmt(create_sessions()).await?;
        // attachments 依赖 sessions（fk_attachments_session SET NULL），必须在 sessions 之后建
        manager.exec_stmt(create_attachments()).await?;
        // 分区表：按后端分支
        match backend {
            DatabaseBackend::Postgres => {
                create_session_events_postgres(manager).await?;
                create_audit_logs_postgres(manager).await?;
            }
            backend => {
                manager.exec_stmt(create_session_events()).await?;
                manager.exec_stmt(create_audit_logs()).await?;
                if backend == DatabaseBackend::MySql {
                    partition_session_events_mysql(manager).await?;
                    partition_audit_logs_mysql(manager).await?;
                }
            }
        }
        // 索引
        for idx in build_indexes() {
            manager.exec_stmt(idx).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 逆序删表（分区随主表自动清除）；DeriveIden 枚举互不同型，宏展开逐表 drop
        macro_rules! drop_table {
            ($($tbl:expr),+ $(,)?) => {
                $(
                    manager
                        .exec_stmt(Table::drop().table($tbl).if_exists().cascade().to_owned())
                        .await?;
                )+
            };
        }
        drop_table![
            AuditLogs::Table,
            SessionEvents::Table,
            // attachments 引用 sessions（FK），必须先删子表再删父表（MySQL 否则 ERROR 1217/3730）
            Attachments::Table,
            Sessions::Table,
            Leases::Table,
            SessionAssignments::Table,
            Nodes::Table,
            ShellRules::Table,
            ApprovalRules::Table,
            McpServers::Table,
            LlmModels::Table,
            LlmProviders::Table,
            Grants::Table,
            PermItems::Table,
            UserRoles::Table,
            RolePermissions::Table,
            Roles::Table,
            OrgUnitMembers::Table,
            OrgUnits::Table,
            ApiTokens::Table,
            UserIdentities::Table,
            Users::Table,
            Tenants::Table,
        ];
        Ok(())
    }
}

// ---------- Iden 定义（sea-orm-migration DeriveIden；枚举名 = 表名 camel、变体 = 列名） ----------

#[derive(DeriveIden)]
enum Tenants {
    Table,
    Id,
    Name,
    BrandRef,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
    TenantId,
    Username,
    DeletedUsername,
    PasswordHash,
    DisplayName,
    IsAdmin,
    CreatedAt,
    DeletedAt,
}

#[derive(DeriveIden)]
enum UserIdentities {
    Table,
    Id,
    UserId,
    Provider,
    ExternalId,
    Raw,
}

#[derive(DeriveIden)]
enum ApiTokens {
    Table,
    Id,
    UserId,
    Name,
    TokenHash,
    LastUsedAt,
    ExpiresAt,
    RevokedAt,
}

#[derive(DeriveIden)]
enum OrgUnits {
    Table,
    Id,
    TenantId,
    ParentId,
    Name,
    IsLeaf,
}

#[derive(DeriveIden)]
enum OrgUnitMembers {
    Table,
    UnitId,
    UserId,
}

#[derive(DeriveIden)]
enum Roles {
    Table,
    Id,
    TenantId,
    Code,
}

#[derive(DeriveIden)]
enum RolePermissions {
    Table,
    RoleId,
    PermCode,
}

#[derive(DeriveIden)]
enum UserRoles {
    Table,
    UserId,
    RoleId,
}

#[derive(DeriveIden)]
enum PermItems {
    Table,
    Id,
    Code,
    ParentId,
}

#[derive(DeriveIden)]
enum Grants {
    Table,
    Id,
    TenantId,
    SubjectType,
    SubjectId,
    ResourceType,
    ResourceId,
    Relation,
    CreatedBy,
    CreatedAt,
}

#[derive(DeriveIden)]
enum LlmProviders {
    Table,
    Id,
    TenantId,
    Name,
    Protocol,
    BaseUrl,
    ApiKeyEnc,
    KeySuffix,
    Enabled,
}

#[derive(DeriveIden)]
enum LlmModels {
    Table,
    Id,
    TenantId,
    ProviderId,
    ModelKey,
    DisplayName,
    Capabilities,
    DefaultChatModelId,
}

#[derive(DeriveIden)]
enum McpServers {
    Table,
    Id,
    TenantId,
    Slug,
    Transport,
    Command,
    Args,
    EnvEnc,
    EnvMask,
    BaseUrl,
    HeadersEnc,
    HeadersMask,
    Enabled,
}

#[derive(DeriveIden)]
enum ApprovalRules {
    Table,
    Id,
    TenantId,
    UserId,
    Scope,
    SessionId,
    Tool,
    Prefix,
    PrefixDigest,
    Fingerprint,
    Enabled,
    ExpiresAt,
    CreatedAt,
}

#[derive(DeriveIden)]
enum ShellRules {
    Table,
    Id,
    TenantId,
    Priority,
    Pattern,
    Action,
    Enabled,
}

#[derive(DeriveIden)]
enum Attachments {
    Table,
    Id,
    TenantId,
    OwnerUserId,
    SessionId,
    Kind,
    Mime,
    Size,
    ObjectKey,
    Digest,
    CreatedAt,
}

#[derive(DeriveIden)]
enum AuditLogs {
    Table,
    CreatedAt,
    Id,
    TenantId,
    UserId,
    Operation,
    ResourceType,
    ResourceId,
    Detail,
    Ip,
}

#[derive(DeriveIden)]
enum Nodes {
    Table,
    NodeId,
    Addr,
    Version,
    Capabilities,
    State,
    LastHeartbeatAt,
    JoinedAt,
}

#[derive(DeriveIden)]
enum SessionAssignments {
    Table,
    SessionId,
    NodeId,
    LeaseExpiresAt,
    Generation,
}

#[derive(DeriveIden)]
enum Leases {
    Table,
    Key,
    OwnerNodeId,
    Generation,
    ExpiresAt,
}

#[derive(DeriveIden)]
enum Sessions {
    Table,
    Id,
    TenantId,
    OwnerUserId,
    Title,
    ModelId,
    Settings,
    Source,
    ForkSessionId,
    ForkOrdinal,
    LastActiveAt,
    CreatedAt,
    UpdatedAt,
    ArchivedAt,
}

#[derive(DeriveIden)]
enum SessionEvents {
    Table,
    SessionId,
    TenantId,
    Ordinal,
    Kind,
    Role,
    AgentPath,
    Text,
    ContentRef,
    ContentDigest,
    Meta,
    InputTokens,
    OutputTokens,
    CreatedAt,
}

// ---------- 建表语句 ----------

fn create_tenants() -> TableCreateStatement {
    Table::create()
        .table(Tenants::Table)
        .if_not_exists()
        .col(ColumnDef::new(Tenants::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Tenants::Name).string_len(128).not_null())
        .col(ColumnDef::new(Tenants::BrandRef).string_len(512)) // 对象存储引用，禁 data URL 入库
        .col(
            ColumnDef::new(Tenants::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn create_users() -> TableCreateStatement {
    Table::create()
        .table(Users::Table)
        .if_not_exists()
        .col(ColumnDef::new(Users::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Users::TenantId).uuid().not_null())
        .col(ColumnDef::new(Users::Username).string_len(64)) // 软删置 NULL（规范 12）
        .col(ColumnDef::new(Users::DeletedUsername).string_len(64))
        .col(
            ColumnDef::new(Users::PasswordHash)
                .string_len(256)
                .not_null(),
        )
        .col(
            ColumnDef::new(Users::DisplayName)
                .string_len(128)
                .not_null(),
        )
        .col(
            ColumnDef::new(Users::IsAdmin)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(Users::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(Users::DeletedAt).timestamp_with_time_zone())
        // 规范 12/13：nullable-unique + tenant_id 前导，无 WHERE 子句（三库公共子集）
        .index(
            Index::create()
                .name("uq_users_tenant_username")
                .table(Users::Table)
                .col(Users::TenantId)
                .col(Users::Username)
                .unique(),
        )
        .to_owned()
}

fn create_user_identities() -> TableCreateStatement {
    Table::create()
        .table(UserIdentities::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(UserIdentities::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(UserIdentities::UserId).uuid().not_null())
        .col(
            ColumnDef::new(UserIdentities::Provider)
                .string_len(64)
                .not_null(),
        )
        .col(
            ColumnDef::new(UserIdentities::ExternalId)
                .string_len(256)
                .not_null(),
        )
        .col(ColumnDef::new(UserIdentities::Raw).json_binary())
        .foreign_key(
            ForeignKey::create()
                .name("fk_user_identities_user")
                .from(UserIdentities::Table, UserIdentities::UserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .index(
            Index::create()
                .name("uq_user_identities_provider_ext")
                .table(UserIdentities::Table)
                .col(UserIdentities::Provider)
                .col(UserIdentities::ExternalId)
                .unique(),
        )
        .to_owned()
}

fn create_api_tokens() -> TableCreateStatement {
    Table::create()
        .table(ApiTokens::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(ApiTokens::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(ApiTokens::UserId).uuid().not_null())
        .col(ColumnDef::new(ApiTokens::Name).string_len(128).not_null())
        .col(
            ColumnDef::new(ApiTokens::TokenHash)
                .binary_len(32)
                .not_null(),
        )
        .col(ColumnDef::new(ApiTokens::LastUsedAt).timestamp_with_time_zone())
        .col(ColumnDef::new(ApiTokens::ExpiresAt).timestamp_with_time_zone())
        .col(ColumnDef::new(ApiTokens::RevokedAt).timestamp_with_time_zone())
        .foreign_key(
            ForeignKey::create()
                .name("fk_api_tokens_user")
                .from(ApiTokens::Table, ApiTokens::UserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .index(
            Index::create()
                .name("uq_api_tokens_hash")
                .table(ApiTokens::Table)
                .col(ApiTokens::TokenHash)
                .unique(),
        )
        .to_owned()
}

fn create_org_units() -> TableCreateStatement {
    Table::create()
        .table(OrgUnits::Table)
        .if_not_exists()
        .col(ColumnDef::new(OrgUnits::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(OrgUnits::TenantId).uuid().not_null())
        .col(ColumnDef::new(OrgUnits::ParentId).uuid())
        .col(ColumnDef::new(OrgUnits::Name).string_len(128).not_null())
        .col(
            ColumnDef::new(OrgUnits::IsLeaf)
                .boolean()
                .not_null()
                .default(false),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_org_units_parent")
                .from(OrgUnits::Table, OrgUnits::ParentId)
                .to(OrgUnits::Table, OrgUnits::Id)
                .on_delete(ForeignKeyAction::Restrict),
        )
        .to_owned()
}

fn create_org_unit_members() -> TableCreateStatement {
    Table::create()
        .table(OrgUnitMembers::Table)
        .if_not_exists()
        .col(ColumnDef::new(OrgUnitMembers::UnitId).uuid().not_null())
        .col(ColumnDef::new(OrgUnitMembers::UserId).uuid().not_null())
        .primary_key(
            Index::create()
                .col(OrgUnitMembers::UnitId)
                .col(OrgUnitMembers::UserId),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_org_unit_members_unit")
                .from(OrgUnitMembers::Table, OrgUnitMembers::UnitId)
                .to(OrgUnits::Table, OrgUnits::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_org_unit_members_user")
                .from(OrgUnitMembers::Table, OrgUnitMembers::UserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn create_roles() -> TableCreateStatement {
    Table::create()
        .table(Roles::Table)
        .if_not_exists()
        .col(ColumnDef::new(Roles::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Roles::TenantId).uuid().not_null())
        .col(ColumnDef::new(Roles::Code).string_len(64).not_null())
        .index(
            Index::create()
                .name("uq_roles_tenant_code")
                .table(Roles::Table)
                .col(Roles::TenantId)
                .col(Roles::Code)
                .unique(),
        ) // 规范 13
        .to_owned()
}

fn create_role_permissions() -> TableCreateStatement {
    Table::create()
        .table(RolePermissions::Table)
        .if_not_exists()
        .col(ColumnDef::new(RolePermissions::RoleId).uuid().not_null())
        .col(
            ColumnDef::new(RolePermissions::PermCode)
                .string_len(64)
                .not_null(),
        ) // FK 豁免①：perm_items 在协调库，应用层校验
        .primary_key(
            Index::create()
                .col(RolePermissions::RoleId)
                .col(RolePermissions::PermCode),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_role_permissions_role")
                .from(RolePermissions::Table, RolePermissions::RoleId)
                .to(Roles::Table, Roles::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn create_user_roles() -> TableCreateStatement {
    Table::create()
        .table(UserRoles::Table)
        .if_not_exists()
        .col(ColumnDef::new(UserRoles::UserId).uuid().not_null())
        .col(ColumnDef::new(UserRoles::RoleId).uuid().not_null())
        .primary_key(
            Index::create()
                .col(UserRoles::UserId)
                .col(UserRoles::RoleId),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_user_roles_user")
                .from(UserRoles::Table, UserRoles::UserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_user_roles_role")
                .from(UserRoles::Table, UserRoles::RoleId)
                .to(Roles::Table, Roles::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn create_perm_items() -> TableCreateStatement {
    Table::create()
        .table(PermItems::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(PermItems::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(PermItems::Code).string_len(64).not_null())
        .col(ColumnDef::new(PermItems::ParentId).uuid())
        .index(
            Index::create()
                .name("uq_perm_items_code")
                .table(PermItems::Table)
                .col(PermItems::Code)
                .unique(),
        )
        .to_owned()
}

fn create_grants() -> TableCreateStatement {
    Table::create()
        .table(Grants::Table)
        .if_not_exists()
        .col(ColumnDef::new(Grants::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Grants::TenantId).uuid().not_null())
        .col(
            ColumnDef::new(Grants::SubjectType)
                .small_integer()
                .not_null()
                .check(Expr::col((Grants::Table, Grants::SubjectType)).between(1, 3)),
        ) // 规范 5
        .col(ColumnDef::new(Grants::SubjectId).uuid().not_null())
        .col(
            ColumnDef::new(Grants::ResourceType)
                .string_len(32)
                .not_null(),
        )
        .col(ColumnDef::new(Grants::ResourceId).uuid().not_null())
        .col(ColumnDef::new(Grants::Relation).string_len(32).not_null())
        .col(ColumnDef::new(Grants::CreatedBy).uuid().not_null())
        .col(
            ColumnDef::new(Grants::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_grants_creator")
                .from(Grants::Table, Grants::CreatedBy)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Restrict),
        )
        .index(
            Index::create()
                .name("uq_grants_full")
                .table(Grants::Table)
                .col(Grants::TenantId)
                .col(Grants::SubjectType)
                .col(Grants::SubjectId)
                .col(Grants::ResourceType)
                .col(Grants::ResourceId)
                .col(Grants::Relation)
                .unique(),
        ) // 规范 13
        .to_owned()
}

fn create_llm_providers() -> TableCreateStatement {
    Table::create()
        .table(LlmProviders::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(LlmProviders::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(LlmProviders::TenantId).uuid().not_null())
        .col(
            ColumnDef::new(LlmProviders::Name)
                .string_len(128)
                .not_null(),
        )
        .col(
            ColumnDef::new(LlmProviders::Protocol)
                .small_integer()
                .not_null()
                .check(Expr::col((LlmProviders::Table, LlmProviders::Protocol)).between(1, 2)),
        )
        .col(
            ColumnDef::new(LlmProviders::BaseUrl)
                .string_len(512)
                .not_null(),
        )
        .col(ColumnDef::new(LlmProviders::ApiKeyEnc).blob())
        .col(ColumnDef::new(LlmProviders::KeySuffix).string_len(8))
        .col(
            ColumnDef::new(LlmProviders::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .to_owned()
}

fn create_llm_models() -> TableCreateStatement {
    Table::create()
        .table(LlmModels::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(LlmModels::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(LlmModels::TenantId).uuid().not_null())
        .col(ColumnDef::new(LlmModels::ProviderId).uuid().not_null())
        .col(
            ColumnDef::new(LlmModels::ModelKey)
                .string_len(128)
                .not_null(),
        )
        .col(
            ColumnDef::new(LlmModels::DisplayName)
                .string_len(128)
                .not_null(),
        )
        .col(ColumnDef::new(LlmModels::Capabilities).json_binary())
        // 规范 12：nullable-unique 自引用（= 本行 id 或 NULL，存 id 非 model_key）
        .col(ColumnDef::new(LlmModels::DefaultChatModelId).uuid())
        .foreign_key(
            ForeignKey::create()
                .name("fk_llm_models_provider")
                .from(LlmModels::Table, LlmModels::ProviderId)
                .to(LlmProviders::Table, LlmProviders::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_llm_models_default_self")
                .from(LlmModels::Table, LlmModels::DefaultChatModelId)
                .to(LlmModels::Table, LlmModels::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .index(
            Index::create()
                .name("uq_llm_models_tenant_provider_key")
                .table(LlmModels::Table)
                .col(LlmModels::TenantId)
                .col(LlmModels::ProviderId)
                .col(LlmModels::ModelKey)
                .unique(),
        )
        .index(
            Index::create()
                .name("uq_llm_models_tenant_default")
                .table(LlmModels::Table)
                .col(LlmModels::TenantId)
                .col(LlmModels::DefaultChatModelId)
                .unique(),
        )
        .to_owned()
}

fn create_mcp_servers() -> TableCreateStatement {
    Table::create()
        .table(McpServers::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(McpServers::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(McpServers::TenantId).uuid().not_null())
        .col(ColumnDef::new(McpServers::Slug).string_len(64).not_null())
        .col(
            ColumnDef::new(McpServers::Transport)
                .small_integer()
                .not_null()
                .check(Expr::col((McpServers::Table, McpServers::Transport)).between(1, 2)),
        )
        .col(ColumnDef::new(McpServers::Command).string_len(512))
        .col(ColumnDef::new(McpServers::Args).json_binary())
        .col(ColumnDef::new(McpServers::EnvEnc).blob())
        .col(ColumnDef::new(McpServers::EnvMask).json_binary())
        .col(ColumnDef::new(McpServers::BaseUrl).string_len(512))
        .col(ColumnDef::new(McpServers::HeadersEnc).blob())
        .col(ColumnDef::new(McpServers::HeadersMask).json_binary())
        .col(
            ColumnDef::new(McpServers::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .index(
            Index::create()
                .name("uq_mcp_servers_tenant_slug")
                .table(McpServers::Table)
                .col(McpServers::TenantId)
                .col(McpServers::Slug)
                .unique(),
        ) // 规范 13
        .to_owned()
}

fn create_approval_rules(backend: DatabaseBackend) -> TableCreateStatement {
    // 规范 12：哨兵值而非 NULL（NULL 免检会令唯一约束对 scope=0 整体失效）。
    // 哨兵默认值按后端分支：sea_query 将 .uuid() 渲染为 MySQL binary(16)，
    // 36 字符字符串字面量会被严格模式拒绝/静默截断为 ASCII 前缀（≠ sqlx 写入的 16 字节零 UUID），
    // 故 MySQL 用 16 字节零值的表达式默认值 DEFAULT (X'00…00')（MySQL ≥ 8.0.13 方支持
    // 括号表达式默认值，低于该版本的 MySQL 不在支持矩阵内）；PG uuid/SQLite uuid_text 保留字符串字面量。
    let session_id_default: Expr = match backend {
        DatabaseBackend::MySql => Expr::cust("X'00000000000000000000000000000000'"),
        _ => Expr::val("00000000-0000-0000-0000-000000000000"),
    };
    Table::create()
        .table(ApprovalRules::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(ApprovalRules::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(ApprovalRules::TenantId).uuid().not_null())
        .col(ColumnDef::new(ApprovalRules::UserId).uuid().not_null())
        .col(
            ColumnDef::new(ApprovalRules::Scope)
                .small_integer()
                .not_null()
                .check(Expr::col((ApprovalRules::Table, ApprovalRules::Scope)).between(0, 1)),
        )
        .col(
            ColumnDef::new(ApprovalRules::SessionId)
                .uuid()
                .not_null()
                .default(session_id_default),
        )
        .col(ColumnDef::new(ApprovalRules::Tool).string_len(64))
        .col(ColumnDef::new(ApprovalRules::Prefix).string_len(512))
        .col(ColumnDef::new(ApprovalRules::PrefixDigest).binary_len(32)) // 规范 7：摘要进唯一索引，禁原串
        .col(ColumnDef::new(ApprovalRules::Fingerprint).string_len(64))
        .col(
            ColumnDef::new(ApprovalRules::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(ColumnDef::new(ApprovalRules::ExpiresAt).timestamp_with_time_zone())
        .col(
            ColumnDef::new(ApprovalRules::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_approval_rules_user")
                .from(ApprovalRules::Table, ApprovalRules::UserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .index(
            Index::create()
                .name("uq_approval_rules_full")
                .table(ApprovalRules::Table)
                .col(ApprovalRules::UserId)
                .col(ApprovalRules::Scope)
                .col(ApprovalRules::SessionId)
                .col(ApprovalRules::Tool)
                .col(ApprovalRules::PrefixDigest)
                .unique(),
        )
        .to_owned()
}

fn create_shell_rules() -> TableCreateStatement {
    Table::create()
        .table(ShellRules::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(ShellRules::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(ShellRules::TenantId).uuid().not_null())
        .col(
            ColumnDef::new(ShellRules::Priority)
                .integer()
                .not_null()
                .default(100),
        )
        .col(
            ColumnDef::new(ShellRules::Pattern)
                .string_len(512)
                .not_null(),
        )
        .col(
            ColumnDef::new(ShellRules::Action)
                .small_integer()
                .not_null()
                .check(Expr::col((ShellRules::Table, ShellRules::Action)).between(0, 2)),
        )
        .col(
            ColumnDef::new(ShellRules::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .to_owned()
}

fn create_attachments() -> TableCreateStatement {
    Table::create()
        .table(Attachments::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(Attachments::Id)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(Attachments::TenantId).uuid().not_null())
        .col(ColumnDef::new(Attachments::OwnerUserId).uuid().not_null())
        .col(ColumnDef::new(Attachments::SessionId).uuid())
        .col(
            ColumnDef::new(Attachments::Kind)
                .small_integer()
                .not_null()
                .check(Expr::col((Attachments::Table, Attachments::Kind)).between(1, 3)),
        )
        .col(ColumnDef::new(Attachments::Mime).string_len(128).not_null())
        .col(ColumnDef::new(Attachments::Size).big_integer().not_null())
        .col(
            ColumnDef::new(Attachments::ObjectKey)
                .string_len(512)
                .not_null(),
        )
        .col(
            ColumnDef::new(Attachments::Digest)
                .binary_len(32)
                .not_null(),
        )
        .col(
            ColumnDef::new(Attachments::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_attachments_owner")
                .from(Attachments::Table, Attachments::OwnerUserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_attachments_session")
                .from(Attachments::Table, Attachments::SessionId)
                .to(Sessions::Table, Sessions::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .to_owned()
}

fn create_nodes() -> TableCreateStatement {
    Table::create()
        .table(Nodes::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(Nodes::NodeId)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(Nodes::Addr).string_len(64).not_null())
        .col(ColumnDef::new(Nodes::Version).string_len(32).not_null())
        .col(ColumnDef::new(Nodes::Capabilities).json_binary())
        .col(
            ColumnDef::new(Nodes::State)
                .small_integer()
                .not_null()
                .check(Expr::col((Nodes::Table, Nodes::State)).between(1, 4)),
        )
        .col(
            ColumnDef::new(Nodes::LastHeartbeatAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Nodes::JoinedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn create_session_assignments() -> TableCreateStatement {
    Table::create()
        .table(SessionAssignments::Table)
        .if_not_exists()
        // FK 豁免①：跨库引用应用层校验
        .col(
            ColumnDef::new(SessionAssignments::SessionId)
                .uuid()
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(SessionAssignments::NodeId).uuid().not_null())
        .col(
            ColumnDef::new(SessionAssignments::LeaseExpiresAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(SessionAssignments::Generation)
                .big_integer()
                .not_null()
                .default(0),
        )
        .to_owned()
}

fn create_leases() -> TableCreateStatement {
    Table::create()
        .table(Leases::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(Leases::Key)
                .string_len(256)
                .not_null()
                .primary_key(),
        )
        .col(
            ColumnDef::new(Leases::OwnerNodeId)
                .string_len(128)
                .not_null(),
        )
        .col(
            ColumnDef::new(Leases::Generation)
                .big_integer()
                .not_null()
                .default(1),
        ) // fencing token 单调
        .col(
            ColumnDef::new(Leases::ExpiresAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn create_sessions() -> TableCreateStatement {
    Table::create()
        .table(Sessions::Table)
        .if_not_exists()
        .col(ColumnDef::new(Sessions::Id).uuid().not_null().primary_key())
        .col(ColumnDef::new(Sessions::TenantId).uuid().not_null())
        .col(ColumnDef::new(Sessions::OwnerUserId).uuid().not_null())
        .col(ColumnDef::new(Sessions::Title).string_len(256))
        .col(ColumnDef::new(Sessions::ModelId).uuid())
        .col(ColumnDef::new(Sessions::Settings).json_binary())
        .col(
            ColumnDef::new(Sessions::Source)
                .small_integer()
                .not_null()
                .check(Expr::col((Sessions::Table, Sessions::Source)).between(1, 3)),
        )
        .col(ColumnDef::new(Sessions::ForkSessionId).uuid())
        .col(ColumnDef::new(Sessions::ForkOrdinal).big_integer())
        .col(
            ColumnDef::new(Sessions::LastActiveAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Sessions::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Sessions::UpdatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(Sessions::ArchivedAt).timestamp_with_time_zone())
        .foreign_key(
            ForeignKey::create()
                .name("fk_sessions_owner")
                .from(Sessions::Table, Sessions::OwnerUserId)
                .to(Users::Table, Users::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_sessions_model")
                .from(Sessions::Table, Sessions::ModelId)
                .to(LlmModels::Table, LlmModels::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_sessions_fork_src")
                .from(Sessions::Table, Sessions::ForkSessionId)
                .to(Sessions::Table, Sessions::Id)
                .on_delete(ForeignKeyAction::Restrict),
        ) // fork 源不得先删
        .to_owned()
}

fn create_session_events() -> TableCreateStatement {
    // SQLite/MySQL 共用形态（MySQL 建后再 ALTER 分区）；PG 走原生 DDL 分支
    Table::create()
        .table(SessionEvents::Table)
        .if_not_exists()
        .col(ColumnDef::new(SessionEvents::SessionId).uuid().not_null()) // FK 豁免②：分区表不建 FK
        .col(ColumnDef::new(SessionEvents::TenantId).uuid().not_null()) // 冗余列：L3 分片路由自包含
        .col(
            ColumnDef::new(SessionEvents::Ordinal)
                .big_integer()
                .not_null(),
        )
        .col(
            ColumnDef::new(SessionEvents::Kind)
                .small_integer()
                .not_null()
                .check(Expr::col((SessionEvents::Table, SessionEvents::Kind)).between(1, 16)),
        )
        .col(
            ColumnDef::new(SessionEvents::Role)
                .small_integer()
                .check(Expr::col((SessionEvents::Table, SessionEvents::Role)).between(1, 4)),
        )
        .col(
            ColumnDef::new(SessionEvents::AgentPath)
                .string_len(128)
                .not_null()
                .default(""),
        )
        .col(ColumnDef::new(SessionEvents::Text).text())
        .col(ColumnDef::new(SessionEvents::ContentRef).string_len(512))
        .col(ColumnDef::new(SessionEvents::ContentDigest).binary_len(32))
        .col(ColumnDef::new(SessionEvents::Meta).json_binary())
        .col(ColumnDef::new(SessionEvents::InputTokens).integer())
        .col(ColumnDef::new(SessionEvents::OutputTokens).integer())
        .col(
            ColumnDef::new(SessionEvents::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .primary_key(
            Index::create()
                .col(SessionEvents::SessionId)
                .col(SessionEvents::Ordinal),
        )
        .to_owned()
}

fn create_audit_logs() -> TableCreateStatement {
    // SQLite/MySQL 共用形态；PG 走原生 DDL 分支。主键 (created_at, id)——规范 10
    Table::create()
        .table(AuditLogs::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(AuditLogs::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(AuditLogs::Id).uuid().not_null()) // UUIDv7 应用层保证跨分区唯一
        .col(ColumnDef::new(AuditLogs::TenantId).uuid().not_null())
        .col(ColumnDef::new(AuditLogs::UserId).uuid()) // FK 豁免②：分区表不建 FK
        .col(
            ColumnDef::new(AuditLogs::Operation)
                .string_len(64)
                .not_null(),
        )
        .col(
            ColumnDef::new(AuditLogs::ResourceType)
                .string_len(32)
                .not_null(),
        )
        .col(ColumnDef::new(AuditLogs::ResourceId).uuid())
        .col(ColumnDef::new(AuditLogs::Detail).json_binary())
        .col(ColumnDef::new(AuditLogs::Ip).string_len(45))
        .primary_key(Index::create().col(AuditLogs::CreatedAt).col(AuditLogs::Id))
        .to_owned()
}

// ---------- 分区分支（规范 10） ----------

async fn partition_session_events_mysql(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // MySQL：PARTITION BY KEY 自动按内建 hash 分 16 区，分区键须含于主键 ✓
    manager
        .get_connection()
        .execute_unprepared(
            "ALTER TABLE session_events PARTITION BY KEY(session_id) PARTITIONS 16;",
        )
        .await?;
    Ok(())
}

async fn partition_audit_logs_mysql(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // MySQL：RANGE COLUMNS 不允许 TIMESTAMP 列（ERROR 1659），故用 RANGE (UNIX_TIMESTAMP(created_at))
    // ——UNIX_TIMESTAMP 是 MySQL 对 TIMESTAMP 列特批的分区函数；p_init 吞历史、p_max 兜底未来；
    // 月度滚动由 singleton 维护任务 REORGANIZE PARTITION p_max 扩展（设计 §2.1 规范 10）。
    // 分区表达式唯一性约束：created_at 已在主键 (created_at, id) 前导，满足 MySQL 分区键规则。
    manager
        .get_connection()
        .execute_unprepared(
            "ALTER TABLE audit_logs PARTITION BY RANGE (UNIX_TIMESTAMP(created_at)) (\
             PARTITION p_init VALUES LESS THAN (UNIX_TIMESTAMP('2026-12-01 00:00:00')),\
             PARTITION p_max VALUES LESS THAN (MAXVALUE));",
        )
        .await?;
    Ok(())
}

async fn create_session_events_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // PG：HASH 分区 + 16 槽（MODULUS 16）；分区表索引建在主表自动传播全部分区。
    // 逐条执行（simple protocol 对多语句串依赖驱动行为，拆开最稳）
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE TABLE IF NOT EXISTS session_events (\
               session_id uuid NOT NULL,\
               tenant_id uuid NOT NULL,\
               ordinal bigint NOT NULL,\
               kind smallint NOT NULL CHECK (kind BETWEEN 1 AND 16),\
               role smallint CHECK (role BETWEEN 1 AND 4),\
               agent_path varchar(128) NOT NULL DEFAULT '',\
               text text,\
               content_ref varchar(512),\
               content_digest bytea,\
               meta jsonb,\
               input_tokens integer,\
               output_tokens integer,\
               created_at timestamptz NOT NULL,\
               PRIMARY KEY (session_id, ordinal)\
             ) PARTITION BY HASH (session_id);",
        )
        .await?;
    manager
        .get_connection()
        .execute_unprepared(
            // 返工对照（WSL 集成测试发现 #3 PG 首迁移必败）：Rust `\` 续行吞掉行首
            // 空白，索引名与 ON 粘连成 idx_session_events_tenantON → PG 语法错。
            // 本文件 PG DDL 全部 6 处续行已补前置空格（续行符只吞换行不吞前导空白
            // 的语义下，空格必须在反斜杠之前落字面量）。
            "CREATE INDEX IF NOT EXISTS idx_session_events_tenant \
             ON session_events (tenant_id, session_id, ordinal);",
        )
        .await?;
    for i in 0..16 {
        manager
            .get_connection()
            .execute_unprepared(&format!(
                "CREATE TABLE IF NOT EXISTS session_events_p{i} \
                 PARTITION OF session_events FOR VALUES WITH (MODULUS 16, REMAINDER {i});"
            ))
            .await?;
    }
    Ok(())
}

async fn create_audit_logs_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // PG：按月 RANGE + DEFAULT 分区兜底；月度滚动由 singleton 维护任务建新分区
    for sql in [
        "CREATE TABLE IF NOT EXISTS audit_logs (\
           created_at timestamptz NOT NULL,\
           id uuid NOT NULL,\
           tenant_id uuid NOT NULL,\
           user_id uuid,\
           operation varchar(64) NOT NULL,\
           resource_type varchar(32) NOT NULL,\
           resource_id uuid,\
           detail jsonb,\
           ip varchar(45),\
           PRIMARY KEY (created_at, id)\
         ) PARTITION BY RANGE (created_at);",
        "CREATE TABLE IF NOT EXISTS audit_logs_p2026_12 \
         PARTITION OF audit_logs FOR VALUES FROM ('2026-12-01') TO ('2027-01-01');",
        "CREATE TABLE IF NOT EXISTS audit_logs_pmax PARTITION OF audit_logs DEFAULT;",
        // 返工对照（同发现 #3）：以下 3 处 idx_audit_logs_* 续行同理补空格——
        // 原形态 idx_audit_logs_tenant[/_user/_op]ON 粘连必败
        "CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant \
         ON audit_logs (tenant_id, created_at);",
        "CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant_user \
         ON audit_logs (tenant_id, user_id, created_at);",
        "CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant_op \
         ON audit_logs (tenant_id, operation, created_at);",
    ] {
        manager.get_connection().execute_unprepared(sql).await?;
    }
    Ok(())
}

// ---------- 索引（回放/列表/审计三组覆盖索引，设计 §2.3 读路径预算） ----------

fn build_indexes() -> Vec<IndexCreateStatement> {
    vec![
        // sessions 列表（规范 9：覆盖索引，零 events 扫描）
        Index::create()
            .name("idx_sessions_tenant_owner_active")
            .table(Sessions::Table)
            .col(Sessions::TenantId)
            .col(Sessions::OwnerUserId)
            .col((Sessions::LastActiveAt, IndexOrder::Desc))
            .to_owned(),
        // session_events 回放（复合主键已覆盖，租户路由索引补 tenant 视角；
        // PG 分支已在原生 DDL 内建同名索引，if_not_exists 幂等吸收）
        Index::create()
            .name("idx_session_events_tenant")
            .table(SessionEvents::Table)
            .if_not_exists()
            .col(SessionEvents::TenantId)
            .col(SessionEvents::SessionId)
            .col(SessionEvents::Ordinal)
            .to_owned(),
        // attachments 列表
        Index::create()
            .name("idx_attachments_tenant_owner_created")
            .table(Attachments::Table)
            .col(Attachments::TenantId)
            .col(Attachments::OwnerUserId)
            .col(Attachments::CreatedAt)
            .to_owned(),
        // audit_logs 三组覆盖索引（MySQL/SQLite 形态；PG 已在原生 DDL 内建，
        // 重复创建由 PG 分支 IF NOT EXISTS 与 Index::create().if_not_exists() 幂等吸收）
        Index::create()
            .name("idx_audit_logs_tenant")
            .table(AuditLogs::Table)
            .if_not_exists()
            .col(AuditLogs::TenantId)
            .col(AuditLogs::CreatedAt)
            .to_owned(),
        Index::create()
            .name("idx_audit_logs_tenant_user")
            .table(AuditLogs::Table)
            .if_not_exists()
            .col(AuditLogs::TenantId)
            .col(AuditLogs::UserId)
            .col(AuditLogs::CreatedAt)
            .to_owned(),
        Index::create()
            .name("idx_audit_logs_tenant_op")
            .table(AuditLogs::Table)
            .if_not_exists()
            .col(AuditLogs::TenantId)
            .col(AuditLogs::Operation)
            .col(AuditLogs::CreatedAt)
            .to_owned(),
        // grants 判定点查（authz 短 TTL 缓存 miss 直查路径）
        Index::create()
            .name("idx_grants_tenant_subject")
            .table(Grants::Table)
            .col(Grants::TenantId)
            .col(Grants::SubjectType)
            .col(Grants::SubjectId)
            .to_owned(),
    ]
}
