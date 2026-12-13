//! 组织管理服务（组织与权限基座 spec §2.1 / §5.2）：租户初始化、团队、成员、角色的写入面
//! 与保护规则。权限判定在 [`super::GrantsBook`]，本模块只维护「谁持有哪个角色」的数据。
//!
//! 约定：
//! - 每个写操作都在**落库之后**才对受影响用户失效权限集缓存（先提交后失效）。
//! - 成员行是权限的唯一入口：分配的角色必须属于该租户，且层级（scope）与挂载位置一致。
//! - 引用的租户 / 团队 / 角色 / 用户不存在或不在本租户 → `NotFound`（与越权同语义，防探测）；
//!   违反保护规则 → `AppError::Org`（4701–4705）；入参不合法 → `AppError::Invalid`。
use super::{GrantsBook, db_err};
use crate::perms::{self, PermKind, RoleScope};
use chrono::{DateTime, Utc};
use db_entities::{role_permissions, roles, team_members, tenant_members};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait,
    IntoActiveModel, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use util::{AppError, AppResult, ErrorCode};
use uuid::Uuid;

/// 每个租户的默认团队名（存量迁移回填同名；首个管理员的团队管理员身份落在这里）。
pub const DEFAULT_TEAM_NAME: &str = "默认团队";

/// 每个团队的默认项目名（必选语义：会话永远有处可挂；迁移为存量团队播种同名行）。
pub const DEFAULT_PROJECT_NAME: &str = "默认项目";

/// 成员列表行：成员行 + 用户 + 角色的投影。
#[derive(Debug, Clone)]
pub struct MemberRow {
    pub user_id: Uuid,
    pub username: Option<String>,
    pub display_name: String,
    pub role_id: Uuid,
    pub role_code: String,
    pub role_name: String,
    pub joined_at: DateTime<Utc>,
}

/// 角色行：角色 + 权限码，按菜单 / 资源分列。
#[derive(Debug, Clone)]
pub struct RoleRow {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub scope: RoleScope,
    pub builtin: bool,
    pub menu_perms: Vec<String>,
    pub resource_perms: Vec<String>,
}

pub struct TenantTeamService {
    db: db_core::Database,
    book: Arc<GrantsBook>,
}

impl TenantTeamService {
    pub fn new(db: db_core::Database, book: Arc<GrantsBook>) -> Self {
        Self { db, book }
    }

    // ---- 租户 ----

    /// 建租户并播种内置角色，在 `conn` 上原子执行（`conn` 是调用方事务时再开一层保存点，
    /// 「建租户 + 建首个管理员账号」可同事务）。给了 `admin`（用户, 操作人）时一并建默认
    /// 团队，并把该用户设为租户管理员与默认团队的团队管理员。
    pub async fn init_tenant_on<C>(
        &self,
        conn: &C,
        name: &str,
        admin: Option<(Uuid, Uuid)>,
    ) -> AppResult<db_entities::tenants::Model>
    where
        C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
    {
        let tenant = db_entities::tenants::ActiveModel {
            id: Set(Uuid::now_v7()),
            name: Set(validate_name(name, "租户名")?),
            brand_ref: Set(None),
            created_at: Set(chrono::Utc::now()),
        };
        let txn = conn.begin().await.map_err(db_err)?;
        let result = async {
            let tenant = tenant.insert(&txn).await.map_err(db_err)?;
            perms::seed_perm_items(&txn).await?;
            seed_builtin_roles(&txn, tenant.id).await?;
            if let Some((user_id, actor)) = admin {
                assert_active_user(&txn, user_id).await?;
                assert_active_user(&txn, actor).await?;
                assign_tenant_admin(&txn, tenant.id, user_id, actor).await?;
            }
            Ok(tenant)
        }
        .await;
        let tenant = finish(txn, result).await?;
        if let Some((user_id, _)) = admin {
            self.book.invalidate_user(user_id).await?;
        }
        Ok(tenant)
    }

    /// [`Self::init_tenant_on`] 的自带事务版本。
    pub async fn init_tenant(
        &self,
        name: &str,
        admin: Option<(Uuid, Uuid)>,
    ) -> AppResult<db_entities::tenants::Model> {
        self.init_tenant_on(self.db.conn(), name, admin).await
    }

    /// 把用户设为租户管理员：加入租户（`tenant_admin`）并成为默认团队的团队管理员
    /// （默认团队不存在则补建）。引导（bootstrap / 桌面配对）用；已是租户成员时拒绝，
    /// 调整既有成员的角色走 [`Self::set_tenant_member_role`]。原子，提交后失效缓存。
    pub async fn grant_tenant_admin(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        actor: Uuid,
    ) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            assert_tenant(&txn, tenant_id).await?;
            assert_active_user(&txn, user_id).await?;
            assert_active_user(&txn, actor).await?;
            if tenant_member_row(&txn, tenant_id, user_id).await?.is_some() {
                return Err(AppError::Invalid("该用户已是本租户成员".into()));
            }
            seed_builtin_roles(&txn, tenant_id).await?;
            assign_tenant_admin(&txn, tenant_id, user_id, actor).await?;
            Ok(())
        }
        .await;
        finish(txn, result).await?;
        self.book.invalidate_user(user_id).await
    }

    /// 补齐租户的内置角色与权限目录（幂等）：旁路建的租户、内置角色集升级后调用。
    pub async fn ensure_tenant_roles(&self, tenant_id: Uuid) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            assert_tenant(&txn, tenant_id).await?;
            perms::seed_perm_items(&txn).await?;
            seed_builtin_roles(&txn, tenant_id).await?;
            Ok(())
        }
        .await;
        finish(txn, result).await
    }

    pub async fn list_tenants(&self) -> AppResult<Vec<db_entities::tenants::Model>> {
        db_entities::tenants::Entity::find()
            .order_by_asc(db_entities::tenants::Column::Id)
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }

    /// 租户的默认团队；不存在则按需补建（迁移只为已有成员的租户建过）。补建需要一个
    /// 创建人：优先该租户的管理员，其次最早的成员；租户没有任何成员时返回 `NotFound`。
    pub async fn default_team_of(&self, tenant_id: Uuid) -> AppResult<Uuid> {
        Ok(self.default_team(tenant_id).await?.id)
    }

    /// [`Self::default_team_of`] 的整行版本（调用方需要创建人等字段时用）。
    pub async fn default_team(&self, tenant_id: Uuid) -> AppResult<db_entities::teams::Model> {
        let conn = self.db.conn();
        if let Some(team) = find_team_by_name(conn, tenant_id, DEFAULT_TEAM_NAME).await? {
            return Ok(team);
        }
        assert_tenant(conn, tenant_id).await?;
        let Some(actor) = self.any_admin(tenant_id).await? else {
            return Err(AppError::NotFound);
        };
        match insert_team(conn, tenant_id, DEFAULT_TEAM_NAME, actor).await {
            Ok(team) => Ok(team),
            // 并发下另一请求可能已建：以库内为准
            Err(_) => find_team_by_name(conn, tenant_id, DEFAULT_TEAM_NAME)
                .await?
                .ok_or(AppError::NotFound),
        }
    }

    /// 租户里任一管理员（最早的持内置 `tenant_admin` 者）；没有管理员则最早的成员；
    /// 没有任何成员返回 None。给 CLI 导入这类「没有操作人上下文」的写入当属主。
    pub async fn any_admin(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>> {
        tenant_admin_of(self.db.conn(), tenant_id).await
    }

    // ---- 团队 ----

    pub async fn create_team(
        &self,
        tenant_id: Uuid,
        name: &str,
        actor: Uuid,
    ) -> AppResult<db_entities::teams::Model> {
        let conn = self.db.conn();
        assert_tenant(conn, tenant_id).await?;
        assert_active_user(conn, actor).await?;
        let name = validate_name(name, "团队名")?;
        // 归档团队保留名字（UNIQUE(tenant_id, name) 不区分归档态）
        assert_team_name_free(conn, tenant_id, &name, None).await?;
        insert_team(conn, tenant_id, &name, actor).await
    }

    /// 未归档的团队，按创建时间升序。
    pub async fn list_teams(&self, tenant_id: Uuid) -> AppResult<Vec<db_entities::teams::Model>> {
        db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .filter(db_entities::teams::Column::ArchivedAt.is_null())
            .order_by_asc(db_entities::teams::Column::CreatedAt)
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }

    /// 改名 / 归档 / 恢复。归档后成员立即失去准入（缓存即时失效）。
    pub async fn update_team(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        name: Option<&str>,
        archived: Option<bool>,
    ) -> AppResult<()> {
        if name.is_none() && archived.is_none() {
            return Ok(());
        }
        let conn = self.db.conn();
        let team = team_of_tenant(conn, tenant_id, team_id).await?;
        let (current_name, was_archived) = (team.name.clone(), team.archived_at.is_some());
        let now_archived = archived.unwrap_or(was_archived);
        let mut am = team.into_active_model();
        if let Some(name) = name {
            let name = validate_name(name, "团队名")?;
            if name != current_name {
                assert_team_name_free(conn, tenant_id, &name, Some(team_id)).await?;
            }
            am.name = Set(name);
        }
        if now_archived != was_archived {
            am.archived_at = Set(now_archived.then_some(chrono::Utc::now()));
        }
        if am.name.is_not_set() && am.archived_at.is_not_set() {
            return Ok(());
        }
        am.update(conn).await.map_err(db_err)?;
        // 归档状态任一方向变化都改变成员的团队准入（关闭时缓存了「无准入」，恢复时须清掉）
        if now_archived != was_archived {
            self.invalidate_team_members(team_id).await?;
        }
        Ok(())
    }

    // ---- 成员 ----

    pub async fn list_tenant_members(&self, tenant_id: Uuid) -> AppResult<Vec<MemberRow>> {
        let conn = self.db.conn();
        assert_tenant(conn, tenant_id).await?;
        let members = tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(tenant_id))
            .order_by_asc(tenant_members::Column::CreatedAt)
            .order_by_asc(tenant_members::Column::UserId)
            .all(conn)
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|m| (m.user_id, m.role_id, m.created_at))
            .collect();
        member_rows(conn, members).await
    }

    /// 把用户加入租户，挂租户级角色（按 code；内置角色 `tenant_admin` / `tenant_member`）。
    pub async fn add_tenant_member(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        role_code: &str,
        actor: Uuid,
    ) -> AppResult<()> {
        let conn = self.db.conn();
        let role = role_by_code(conn, tenant_id, role_code).await?;
        require_level(&role, RoleScope::Tenant)?;
        assert_active_user(conn, user_id).await?;
        assert_active_user(conn, actor).await?;
        if tenant_member_row(conn, tenant_id, user_id).await?.is_some() {
            return Err(AppError::Invalid("该用户已是本租户成员".into()));
        }
        insert_tenant_member(conn, tenant_id, user_id, role.id, actor).await?;
        self.book.invalidate_user(user_id).await
    }

    /// 调整租户成员的角色（按 code）。
    pub async fn set_tenant_member_role(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        role_code: &str,
    ) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            let role = role_by_code(&txn, tenant_id, role_code).await?;
            require_level(&role, RoleScope::Tenant)?;
            let Some(current) = tenant_member_row(&txn, tenant_id, user_id).await? else {
                return Err(AppError::NotFound);
            };
            if current.role_id != role.id {
                assert_not_last_tenant_admin(&txn, tenant_id, user_id).await?;
                let mut am = current.into_active_model();
                am.role_id = Set(role.id);
                am.update(&txn).await.map_err(db_err)?;
            }
            Ok(())
        }
        .await;
        finish(txn, result).await?;
        self.book.invalidate_user(user_id).await
    }

    /// 移除租户成员，并连带移除其在本租户全部团队的成员关系。
    pub async fn remove_tenant_member(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            if tenant_member_row(&txn, tenant_id, user_id).await?.is_none() {
                return Err(AppError::NotFound);
            }
            assert_not_last_tenant_admin(&txn, tenant_id, user_id).await?;
            let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
                .select_only()
                .column(db_entities::teams::Column::Id)
                .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
                .into_tuple()
                .all(&txn)
                .await
                .map_err(db_err)?;
            if !team_ids.is_empty() {
                team_members::Entity::delete_many()
                    .filter(team_members::Column::UserId.eq(user_id))
                    .filter(team_members::Column::TeamId.is_in(team_ids))
                    .exec(&txn)
                    .await
                    .map_err(db_err)?;
            }
            tenant_members::Entity::delete_by_id((tenant_id, user_id))
                .exec(&txn)
                .await
                .map_err(db_err)?;
            Ok(())
        }
        .await;
        finish(txn, result).await?;
        self.book.invalidate_user(user_id).await
    }

    pub async fn list_team_members(&self, team_id: Uuid) -> AppResult<Vec<MemberRow>> {
        let conn = self.db.conn();
        db_entities::teams::Entity::find_by_id(team_id)
            .one(conn)
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let members = team_members::Entity::find()
            .filter(team_members::Column::TeamId.eq(team_id))
            .order_by_asc(team_members::Column::CreatedAt)
            .order_by_asc(team_members::Column::UserId)
            .all(conn)
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|m| (m.user_id, m.role_id, m.created_at))
            .collect();
        member_rows(conn, members).await
    }

    /// 把租户成员拉进团队，挂团队级角色（按 id）。不是该租户成员 → 4705。
    pub async fn add_team_member(
        &self,
        team_id: Uuid,
        user_id: Uuid,
        role_id: Uuid,
        actor: Uuid,
    ) -> AppResult<()> {
        let conn = self.db.conn();
        let team = active_team(conn, team_id).await?;
        // 校验顺序（spec §5.4）：成员资格类错误（4705/404 防探测）先于角色参数
        // 有效性——非本租户成员的探测不得借无效 role_id 提前拿到不同错误码
        assert_active_user(conn, user_id).await?;
        assert_active_user(conn, actor).await?;
        if tenant_member_row(conn, team.tenant_id, user_id)
            .await?
            .is_none()
        {
            return Err(AppError::Org(
                ErrorCode::NOT_TENANT_MEMBER,
                "成员必须先属于该租户".into(),
            ));
        }
        if team_member_row(conn, team_id, user_id).await?.is_some() {
            return Err(AppError::Invalid("该用户已是本团队成员".into()));
        }
        let role = role_of_tenant(conn, team.tenant_id, role_id).await?;
        require_level(&role, RoleScope::Team)?;
        insert_team_member(conn, team_id, user_id, role.id, actor).await?;
        self.book.invalidate_user(user_id).await
    }

    /// 调整团队成员的角色（按 id）。
    pub async fn set_team_member_role(
        &self,
        team_id: Uuid,
        user_id: Uuid,
        role_id: Uuid,
    ) -> AppResult<()> {
        let conn = self.db.conn();
        let team = active_team(conn, team_id).await?;
        let role = role_of_tenant(conn, team.tenant_id, role_id).await?;
        require_level(&role, RoleScope::Team)?;
        let Some(current) = team_member_row(conn, team_id, user_id).await? else {
            return Err(AppError::NotFound);
        };
        if current.role_id != role.id {
            let mut am = current.into_active_model();
            am.role_id = Set(role.id);
            am.update(conn).await.map_err(db_err)?;
        }
        self.book.invalidate_user(user_id).await
    }

    /// 移除团队成员（租户成员身份保留）。
    pub async fn remove_team_member(&self, team_id: Uuid, user_id: Uuid) -> AppResult<()> {
        let conn = self.db.conn();
        active_team(conn, team_id).await?;
        if team_member_row(conn, team_id, user_id).await?.is_none() {
            return Err(AppError::NotFound);
        }
        team_members::Entity::delete_by_id((team_id, user_id))
            .exec(conn)
            .await
            .map_err(db_err)?;
        self.book.invalidate_user(user_id).await
    }

    /// 清除用户在全部租户 / 团队的成员关系（账号停用或删除时调用）。整体原子：该用户
    /// 只要是任一租户的最后一个租户管理员，整个操作被拒。
    pub async fn remove_user_everywhere(&self, user_id: Uuid) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            let memberships = tenant_members::Entity::find()
                .filter(tenant_members::Column::UserId.eq(user_id))
                .all(&txn)
                .await
                .map_err(db_err)?;
            for m in &memberships {
                assert_not_last_tenant_admin(&txn, m.tenant_id, user_id).await?;
            }
            team_members::Entity::delete_many()
                .filter(team_members::Column::UserId.eq(user_id))
                .exec(&txn)
                .await
                .map_err(db_err)?;
            tenant_members::Entity::delete_many()
                .filter(tenant_members::Column::UserId.eq(user_id))
                .exec(&txn)
                .await
                .map_err(db_err)?;
            Ok(())
        }
        .await;
        finish(txn, result).await?;
        self.book.invalidate_user(user_id).await
    }

    // ---- 角色 ----

    pub async fn list_roles(
        &self,
        tenant_id: Uuid,
        scope: Option<RoleScope>,
    ) -> AppResult<Vec<RoleRow>> {
        let mut query = roles::Entity::find().filter(roles::Column::TenantId.eq(tenant_id));
        if let Some(scope) = scope {
            query = query.filter(roles::Column::Scope.eq(scope.code()));
        }
        let role_list = query
            .order_by_asc(roles::Column::CreatedAt)
            .order_by_asc(roles::Column::Code)
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let role_ids: Vec<Uuid> = role_list.iter().map(|r| r.id).collect();
        let mut by_role: HashMap<Uuid, Vec<String>> = HashMap::new();
        if !role_ids.is_empty() {
            for p in role_permissions::Entity::find()
                .filter(role_permissions::Column::RoleId.is_in(role_ids))
                .all(self.db.conn())
                .await
                .map_err(db_err)?
            {
                by_role.entry(p.role_id).or_default().push(p.perm_code);
            }
        }
        let mut rows: Vec<RoleRow> = role_list
            .into_iter()
            .map(|r| RoleRow {
                id: r.id,
                code: r.code,
                name: r.name,
                scope: RoleScope::from_code(r.scope).unwrap_or(RoleScope::Tenant),
                builtin: r.builtin,
                menu_perms: perms_of_kind(&by_role, r.id, PermKind::Menu),
                resource_perms: perms_of_kind(&by_role, r.id, PermKind::Resource),
            })
            .collect();
        for row in &mut rows {
            row.menu_perms.sort();
            row.resource_perms.sort();
        }
        Ok(rows)
    }

    /// 自定义角色：code 只能是小写字母 / 数字 / 下划线，不得与内置角色同名；权限码必须
    /// 在该 scope 下可持有。
    pub async fn create_role(
        &self,
        tenant_id: Uuid,
        code: &str,
        name: &str,
        scope: RoleScope,
        perms: &[String],
    ) -> AppResult<RoleRow> {
        let conn = self.db.conn();
        assert_tenant(conn, tenant_id).await?;
        let code = validate_role_code(code)?;
        let name = validate_name(name, "角色显示名")?;
        let perms = validate_role_perms(scope, perms)?;
        if find_role_by_code(conn, tenant_id, &code).await?.is_some() {
            return Err(AppError::Invalid(format!("角色 code {code} 已存在")));
        }
        let txn = conn.begin().await.map_err(db_err)?;
        let result = async {
            let role = roles::ActiveModel {
                id: Set(Uuid::now_v7()),
                tenant_id: Set(tenant_id),
                code: Set(code.clone()),
                name: Set(name.clone()),
                scope: Set(scope.code()),
                builtin: Set(false),
                created_at: Set(chrono::Utc::now()),
            }
            .insert(&txn)
            .await
            .map_err(db_err)?;
            replace_role_perms(&txn, role.id, &perms).await?;
            Ok(role.id)
        }
        .await;
        let id = finish(txn, result).await?;
        let (menu_perms, resource_perms) = perms
            .iter()
            .cloned()
            .partition(|c| perms::def(c.as_str()).is_some_and(|d| d.kind == PermKind::Menu));
        Ok(RoleRow {
            id,
            code,
            name,
            scope,
            builtin: false,
            menu_perms,
            resource_perms,
        })
    }

    /// 改自定义角色的显示名 / 权限集（内置角色 4702）。权限集变更对持有该角色的全部
    /// 成员即时生效。
    pub async fn update_role(
        &self,
        tenant_id: Uuid,
        role_id: Uuid,
        name: Option<&str>,
        perms: Option<&[String]>,
    ) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            let role = role_of_tenant(&txn, tenant_id, role_id).await?;
            if role.builtin {
                return Err(AppError::Org(
                    ErrorCode::BUILTIN_ROLE_IMMUTABLE,
                    "内置角色不可修改".into(),
                ));
            }
            if name.is_none() && perms.is_none() {
                return Ok(Vec::new());
            }
            let name = match name {
                Some(name) => Some(validate_name(name, "角色显示名")?),
                None => None,
            };
            let perms = match perms {
                Some(perms) => Some(validate_role_perms(
                    RoleScope::from_code(role.scope).unwrap_or(RoleScope::Tenant),
                    perms,
                )?),
                None => None,
            };
            if let Some(name) = name {
                let mut am = role.into_active_model();
                am.name = Set(name);
                am.update(&txn).await.map_err(db_err)?;
            }
            if let Some(perms) = perms {
                replace_role_perms(&txn, role_id, &perms).await?;
            }
            role_holders(&txn, role_id).await
        }
        .await;
        for user_id in finish(txn, result).await? {
            self.book.invalidate_user(user_id).await?;
        }
        Ok(())
    }

    /// 删除自定义角色：内置角色 4702；仍被成员引用 4703。
    pub async fn delete_role(&self, tenant_id: Uuid, role_id: Uuid) -> AppResult<()> {
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            let role = role_of_tenant(&txn, tenant_id, role_id).await?;
            if role.builtin {
                return Err(AppError::Org(
                    ErrorCode::BUILTIN_ROLE_IMMUTABLE,
                    "内置角色不可删除".into(),
                ));
            }
            if !role_holders(&txn, role_id).await?.is_empty() {
                return Err(AppError::Org(
                    ErrorCode::ROLE_IN_USE,
                    "角色仍被成员引用，不可删除".into(),
                ));
            }
            role_permissions::Entity::delete_many()
                .filter(role_permissions::Column::RoleId.eq(role_id))
                .exec(&txn)
                .await
                .map_err(db_err)?;
            roles::Entity::delete_by_id(role_id)
                .exec(&txn)
                .await
                .map_err(db_err)?;
            Ok(())
        }
        .await;
        finish(txn, result).await
    }

    /// 归档团队后，成员的团队准入缓存须立即失效。
    async fn invalidate_team_members(&self, team_id: Uuid) -> AppResult<()> {
        let user_ids: Vec<Uuid> = team_members::Entity::find()
            .select_only()
            .column(team_members::Column::UserId)
            .filter(team_members::Column::TeamId.eq(team_id))
            .into_tuple()
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        for user_id in user_ids {
            self.book.invalidate_user(user_id).await?;
        }
        Ok(())
    }
}

/// 事务收尾：Ok 提交，Err 回滚并透传原错误。
async fn finish<T>(txn: DatabaseTransaction, result: AppResult<T>) -> AppResult<T> {
    match result {
        Ok(value) => {
            txn.commit().await.map_err(db_err)?;
            Ok(value)
        }
        Err(e) => {
            txn.rollback().await.ok();
            Err(e)
        }
    }
}

// ---- 校验 ----

fn validate_name(value: &str, what: &str) -> AppResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AppError::Invalid(format!("{what}不能为空")));
    }
    if trimmed.chars().count() > 128 {
        return Err(AppError::Invalid(format!("{what}长度不能超过 128 个字符")));
    }
    Ok(trimmed.to_string())
}

fn validate_role_code(code: &str) -> AppResult<String> {
    let code = code.trim();
    let well_formed = !code.is_empty()
        && code.len() <= 64
        && code
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !well_formed {
        return Err(AppError::Invalid(
            "角色 code 只能由小写字母、数字、下划线组成，长度 1..=64".into(),
        ));
    }
    if perms::builtin_role(code).is_some() {
        return Err(AppError::Invalid(format!(
            "角色 code {code} 与内置角色冲突"
        )));
    }
    Ok(code.to_string())
}

/// 角色权限集校验：每个码必须在该 scope 下可持有；去重保序。
fn validate_role_perms(scope: RoleScope, perms: &[String]) -> AppResult<Vec<String>> {
    let mut out = Vec::with_capacity(perms.len());
    let mut seen = HashSet::new();
    for code in perms {
        if !perms::role_may_hold(scope, code) {
            return Err(AppError::Invalid(format!(
                "该层级的角色不可持有权限码 {code}"
            )));
        }
        if seen.insert(code.as_str()) {
            out.push(code.clone());
        }
    }
    Ok(out)
}

/// 分配的角色的 scope 必须与挂载层级一致。
fn require_level(role: &roles::Model, level: RoleScope) -> AppResult<()> {
    if RoleScope::from_code(role.scope) == Some(level) {
        return Ok(());
    }
    Err(AppError::Invalid(match level {
        RoleScope::Tenant => "租户成员只能挂租户级角色".to_string(),
        RoleScope::Team => "团队成员只能挂团队级角色".to_string(),
    }))
}

fn perms_of_kind(
    by_role: &HashMap<Uuid, Vec<String>>,
    role_id: Uuid,
    kind: PermKind,
) -> Vec<String> {
    by_role
        .get(&role_id)
        .map(|codes| {
            codes
                .iter()
                .filter(|c| perms::def(c).is_some_and(|d| d.kind == kind))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

// ---- 查询（事务内外通用）----

async fn assert_tenant<C: ConnectionTrait>(conn: &C, tenant_id: Uuid) -> AppResult<()> {
    db_entities::tenants::Entity::find_by_id(tenant_id)
        .one(conn)
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)
        .map(|_| ())
}

/// 用户必须存在且未软删。
async fn assert_active_user<C: ConnectionTrait>(conn: &C, user_id: Uuid) -> AppResult<()> {
    db_entities::users::Entity::find_by_id(user_id)
        .filter(db_entities::users::Column::DeletedAt.is_null())
        .one(conn)
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)
        .map(|_| ())
}

async fn find_role_by_code<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    code: &str,
) -> AppResult<Option<roles::Model>> {
    roles::Entity::find()
        .filter(roles::Column::TenantId.eq(tenant_id))
        .filter(roles::Column::Code.eq(code))
        .one(conn)
        .await
        .map_err(db_err)
}

async fn role_by_code<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    code: &str,
) -> AppResult<roles::Model> {
    find_role_by_code(conn, tenant_id, code)
        .await?
        .ok_or(AppError::NotFound)
}

/// 角色必须属于该租户（他租户的角色 id 等同不存在）。
async fn role_of_tenant<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    role_id: Uuid,
) -> AppResult<roles::Model> {
    roles::Entity::find_by_id(role_id)
        .filter(roles::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)
}

async fn find_team_by_name<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    name: &str,
) -> AppResult<Option<db_entities::teams::Model>> {
    db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
        .filter(db_entities::teams::Column::Name.eq(name))
        .filter(db_entities::teams::Column::ArchivedAt.is_null())
        .one(conn)
        .await
        .map_err(db_err)
}

/// 团队名在租户内未被占用（`except` = 改名时排除自己）。
async fn assert_team_name_free<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    name: &str,
    except: Option<Uuid>,
) -> AppResult<()> {
    let taken = db_entities::teams::Entity::find()
        .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
        .filter(db_entities::teams::Column::Name.eq(name))
        .all(conn)
        .await
        .map_err(db_err)?
        .into_iter()
        .any(|t| Some(t.id) != except);
    if taken {
        return Err(AppError::Invalid(format!("团队名 {name} 已存在")));
    }
    Ok(())
}

async fn team_of_tenant<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    team_id: Uuid,
) -> AppResult<db_entities::teams::Model> {
    db_entities::teams::Entity::find_by_id(team_id)
        .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await
        .map_err(db_err)?
        .ok_or(AppError::NotFound)
}

/// 团队必须存在且未归档（归档团队不可进入，等同不存在）。
async fn active_team<C: ConnectionTrait>(
    conn: &C,
    team_id: Uuid,
) -> AppResult<db_entities::teams::Model> {
    find_team(conn, team_id)
        .await?
        .filter(|team| team.archived_at.is_none())
        .ok_or(AppError::NotFound)
}

async fn find_team<C: ConnectionTrait>(
    conn: &C,
    team_id: Uuid,
) -> AppResult<Option<db_entities::teams::Model>> {
    db_entities::teams::Entity::find_by_id(team_id)
        .one(conn)
        .await
        .map_err(db_err)
}

async fn tenant_member_row<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<Option<tenant_members::Model>> {
    tenant_members::Entity::find_by_id((tenant_id, user_id))
        .one(conn)
        .await
        .map_err(db_err)
}

async fn team_member_row<C: ConnectionTrait>(
    conn: &C,
    team_id: Uuid,
    user_id: Uuid,
) -> AppResult<Option<team_members::Model>> {
    team_members::Entity::find_by_id((team_id, user_id))
        .one(conn)
        .await
        .map_err(db_err)
}

/// 持有该角色的全部用户（租户成员行与团队成员行两侧）。
async fn role_holders<C: ConnectionTrait>(conn: &C, role_id: Uuid) -> AppResult<Vec<Uuid>> {
    let mut ids: Vec<Uuid> = tenant_members::Entity::find()
        .select_only()
        .column(tenant_members::Column::UserId)
        .filter(tenant_members::Column::RoleId.eq(role_id))
        .into_tuple()
        .all(conn)
        .await
        .map_err(db_err)?;
    ids.extend(
        team_members::Entity::find()
            .select_only()
            .column(team_members::Column::UserId)
            .filter(team_members::Column::RoleId.eq(role_id))
            .into_tuple::<Uuid>()
            .all(conn)
            .await
            .map_err(db_err)?,
    );
    Ok(ids)
}

/// 最后一个租户管理员保护：`user_id` 在该租户持内置 `tenant_admin` 且是唯一持有者时，
/// 任何移除 / 降级都拒绝（4701）。
async fn assert_not_last_tenant_admin<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<()> {
    let Some(member) = tenant_member_row(conn, tenant_id, user_id).await? else {
        return Ok(());
    };
    let Some(role) = roles::Entity::find_by_id(member.role_id)
        .one(conn)
        .await
        .map_err(db_err)?
    else {
        return Ok(());
    };
    if role.builtin && role.code == perms::TENANT_ADMIN {
        let holders = tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(tenant_id))
            .filter(tenant_members::Column::RoleId.eq(role.id))
            .count(conn)
            .await
            .map_err(db_err)?;
        if holders <= 1 {
            return Err(AppError::Org(
                ErrorCode::LAST_TENANT_ADMIN,
                "不能移除或降级最后一个租户管理员".into(),
            ));
        }
    }
    Ok(())
}

/// 租户里任一管理员（优先），否则最早的成员；没有任何成员返回 None。
async fn tenant_admin_of<C: ConnectionTrait>(conn: &C, tenant_id: Uuid) -> AppResult<Option<Uuid>> {
    let members = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .order_by_asc(tenant_members::Column::CreatedAt)
        .all(conn)
        .await
        .map_err(db_err)?;
    let admin_role_ids: Vec<Uuid> = find_role_by_code(conn, tenant_id, perms::TENANT_ADMIN)
        .await?
        .into_iter()
        .filter(|r| r.builtin)
        .map(|r| r.id)
        .collect();
    Ok(members
        .iter()
        .find(|m| admin_role_ids.contains(&m.role_id))
        .or(members.first())
        .map(|m| m.user_id))
}

// ---- 写入（事务内外通用）----

async fn insert_team<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    name: &str,
    actor: Uuid,
) -> AppResult<db_entities::teams::Model> {
    let team = db_entities::teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant_id),
        name: Set(name.to_string()),
        created_by: Set(actor),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(conn)
    .await
    .map_err(db_err)?;
    // 必选语义（P2 决策①）：每个团队建成即带「默认项目」——会话永远有处可挂
    // （迁移为存量团队播种同名项目；运行时新建团队在此对齐）
    seed_default_project(conn, tenant_id, team.id, actor).await?;
    Ok(team)
}

/// 团队的默认项目行播种（NOT EXISTS 幂等——迁移已播的团队跳过，并发以库内为准）。
async fn seed_default_project<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    team_id: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    let taken = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team_id))
        .filter(db_entities::projects::Column::Name.eq(DEFAULT_PROJECT_NAME))
        .all(conn)
        .await
        .map_err(db_err)?;
    if !taken.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant_id),
        team_id: Set(team_id),
        name: Set(DEFAULT_PROJECT_NAME.to_string()),
        description: Set(None),
        created_by: Set(actor),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

async fn insert_tenant_member<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    role_id: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    tenant_members::ActiveModel {
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role_id: Set(role_id),
        created_by: Set(actor),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

async fn insert_team_member<C: ConnectionTrait>(
    conn: &C,
    team_id: Uuid,
    user_id: Uuid,
    role_id: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    team_members::ActiveModel {
        team_id: Set(team_id),
        user_id: Set(user_id),
        role_id: Set(role_id),
        created_by: Set(actor),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// 管理员身份落位（事务内；内置角色须已播种）：租户成员行（`tenant_admin`）+
/// 默认团队的团队成员行（`team_admin`；默认团队不存在则以 `actor` 为创建人补建）。
async fn assign_tenant_admin<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    let tenant_admin = role_by_code(conn, tenant_id, perms::TENANT_ADMIN).await?;
    let team_admin = role_by_code(conn, tenant_id, perms::TEAM_ADMIN).await?;
    let team = match find_team_by_name(conn, tenant_id, DEFAULT_TEAM_NAME).await? {
        Some(team) => team,
        None => insert_team(conn, tenant_id, DEFAULT_TEAM_NAME, actor).await?,
    };
    insert_tenant_member(conn, tenant_id, user_id, tenant_admin.id, actor).await?;
    insert_team_member(conn, team.id, user_id, team_admin.id, actor).await?;
    Ok(())
}

/// 播种四个内置角色及其权限集（幂等：已存在的 code 跳过）。
async fn seed_builtin_roles<C: ConnectionTrait>(conn: &C, tenant_id: Uuid) -> AppResult<()> {
    for def in perms::BUILTIN_ROLES {
        if find_role_by_code(conn, tenant_id, def.code)
            .await?
            .is_some()
        {
            continue;
        }
        let role = roles::ActiveModel {
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant_id),
            code: Set(def.code.to_string()),
            name: Set(def.name.to_string()),
            scope: Set(def.scope.code()),
            builtin: Set(true),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(conn)
        .await
        .map_err(db_err)?;
        let codes: Vec<String> = def.perms.iter().map(|c| c.to_string()).collect();
        replace_role_perms(conn, role.id, &codes).await?;
    }
    Ok(())
}

async fn replace_role_perms<C: ConnectionTrait>(
    conn: &C,
    role_id: Uuid,
    perms: &[String],
) -> AppResult<()> {
    role_permissions::Entity::delete_many()
        .filter(role_permissions::Column::RoleId.eq(role_id))
        .exec(conn)
        .await
        .map_err(db_err)?;
    if perms.is_empty() {
        return Ok(());
    }
    role_permissions::Entity::insert_many(perms.iter().map(|code| role_permissions::ActiveModel {
        role_id: Set(role_id),
        perm_code: Set(code.clone()),
    }))
    .exec(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// 成员行投影：批量补用户与角色信息。
async fn member_rows<C: ConnectionTrait>(
    conn: &C,
    members: Vec<(Uuid, Uuid, DateTime<Utc>)>,
) -> AppResult<Vec<MemberRow>> {
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let user_ids: Vec<Uuid> = members.iter().map(|m| m.0).collect();
    let role_ids: Vec<Uuid> = members.iter().map(|m| m.1).collect();
    let users: HashMap<Uuid, db_entities::users::Model> = db_entities::users::Entity::find()
        .filter(db_entities::users::Column::Id.is_in(user_ids))
        .all(conn)
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|u| (u.id, u))
        .collect();
    let roles_by_id: HashMap<Uuid, roles::Model> = roles::Entity::find()
        .filter(roles::Column::Id.is_in(role_ids))
        .all(conn)
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    Ok(members
        .into_iter()
        .map(|(user_id, role_id, joined_at)| {
            let user = users.get(&user_id);
            let role = roles_by_id.get(&role_id);
            MemberRow {
                user_id,
                username: user.and_then(|u| u.username.clone()),
                display_name: user.map(|u| u.display_name.clone()).unwrap_or_default(),
                role_id,
                role_code: role.map(|r| r.code.clone()).unwrap_or_default(),
                role_name: role.map(|r| r.name.clone()).unwrap_or_default(),
                joined_at,
            }
        })
        .collect())
}
