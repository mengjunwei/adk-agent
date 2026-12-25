//! skills 表实体访问薄层（find/insert/update/delete/count/list）+ frontmatter
//! 解析产物 → 冗余列映射。行 ↔ frontmatter 的唯一映射点（列表/回读免重复解析
//! 的冗余面）；租户过滤一律显式 `Column::TenantId.eq`（mcp-admin 同款形态）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use util::{AppError, AppResult};
use uuid::Uuid;

pub(super) fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 解析产物 → 冗余列增量（description/tags/allowed_tools/refs/trigger_only/
/// version）。version 语义：frontmatter 透传为基线，调用方可后置以显式 patch
/// 覆盖（admin::update 的 patch.version 优先裁定）。
pub(super) fn apply_parsed(
    am: &mut db_entities::skills::ActiveModel,
    parsed: &adk_skill::ParsedSkill,
) {
    am.description = Set(parsed.description.clone());
    am.tags = Set(serde_json::json!(parsed.tags));
    am.allowed_tools = Set(serde_json::json!(parsed.allowed_tools));
    am.refs = Set(serde_json::json!(parsed.references));
    am.trigger_only = Set(parsed.trigger);
    am.version = Set(parsed.version.clone());
}

/// 按 id + 租户取行（delete/update/set_enabled 的存在性与归属校验入口——
/// delete_by_id 影响行数区分不了"不存在"与"租户不符"，mcp-admin 同款先查后动）。
pub(super) async fn find_by_id(
    db: &db_core::Database,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<Option<db_entities::skills::Model>> {
    db_entities::skills::Entity::find_by_id(id)
        .filter(db_entities::skills::Column::TenantId.eq(tenant_id))
        .one(db.conn())
        .await
        .map_err(db_err)
}

/// 按租户 + 团队 + slug 查行（create 的 UNIQUE(team_id, slug) 幂等前置——裸约束
/// 冲突会以 Database 错误浮出，先查转 Conflict 更贴管理面语义）。
pub(super) async fn find_by_slug(
    db: &db_core::Database,
    tenant_id: Uuid,
    team_id: Uuid,
    slug: &str,
) -> AppResult<Option<db_entities::skills::Model>> {
    db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::TenantId.eq(tenant_id))
        .filter(db_entities::skills::Column::TeamId.eq(team_id))
        .filter(db_entities::skills::Column::Slug.eq(slug))
        .one(db.conn())
        .await
        .map_err(db_err)
}

/// 租户行计数（create 的 max_per_tenant 上限校验输入）。
pub(super) async fn count_tenant(db: &db_core::Database, tenant_id: Uuid) -> AppResult<u64> {
    db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::TenantId.eq(tenant_id))
        .count(db.conn())
        .await
        .map_err(db_err)
}

/// 团队行列表（管理 list 投影输入；只读路径走读池）——组织基座 Task 3.2：列表
/// 按团队面（团队是资源归属域）。
pub(super) async fn list_team(
    db: &db_core::Database,
    team_id: Uuid,
) -> AppResult<Vec<db_entities::skills::Model>> {
    db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::TeamId.eq(team_id))
        .all(db.read_conn())
        .await
        .map_err(db_err)
}

/// 全表行（reconcile 启动对账输入——DB 权威全集，含禁用行）。
pub(super) async fn list_all(db: &db_core::Database) -> AppResult<Vec<db_entities::skills::Model>> {
    db_entities::skills::Entity::find()
        .all(db.read_conn())
        .await
        .map_err(db_err)
}

/// 插行（create 写穿后段；caller 负责插行失败的文件互补删除）。
pub(super) async fn insert(
    db: &db_core::Database,
    am: db_entities::skills::ActiveModel,
) -> AppResult<db_entities::skills::Model> {
    am.insert(db.conn()).await.map_err(db_err)
}

/// 更行（update/set_enabled 后段；caller 负责失败分支的文件互补删除）。
pub(super) async fn update(
    db: &db_core::Database,
    am: db_entities::skills::ActiveModel,
) -> AppResult<db_entities::skills::Model> {
    am.update(db.conn()).await.map_err(db_err)
}

/// 删行（delete；归属校验已在 find_by_id 完成，此处按主键 + 租户过滤直删）。
pub(super) async fn delete_by_id(
    db: &db_core::Database,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    db_entities::skills::Entity::delete_by_id(id)
        .filter(db_entities::skills::Column::TenantId.eq(tenant_id))
        .exec(db.conn())
        .await
        .map(|_| ())
        .map_err(db_err)
}

/// 按来源插件查技能行（插件启停/卸载级联定位——只返回该插件携带的技能行）。
pub(super) async fn find_by_plugin(
    db: &db_core::Database,
    plugin_id: Uuid,
) -> AppResult<Vec<db_entities::skills::Model>> {
    db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::PluginId.eq(plugin_id))
        .all(db.conn())
        .await
        .map_err(db_err)
}

/// 查询团队内启用行 UUID 集合（运行时 SkillIndex 的 DB 启用白名单）。
pub(super) async fn list_enabled_ids(
    db: &db_core::Database,
    team_id: Uuid,
) -> AppResult<std::collections::HashSet<Uuid>> {
    let rows = db_entities::skills::Entity::find()
        .filter(db_entities::skills::Column::TeamId.eq(team_id))
        .filter(db_entities::skills::Column::Enabled.eq(true))
        .all(db.conn())
        .await
        .map_err(db_err)?;
    Ok(rows.into_iter().map(|m| m.id).collect())
}
