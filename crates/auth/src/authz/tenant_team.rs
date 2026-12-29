//! 组织管理服务（组织与权限基座 spec §2.1 / §5.2）：租户初始化、团队、成员、角色的写入面
//! 与保护规则。权限判定在 [`super::GrantsBook`]，本模块只维护「谁持有哪个角色」的数据。
//!
//! 约定：
//! - 每个写操作都在**落库之后**才对受影响用户失效权限集缓存（先提交后失效）。
//! - 成员行是权限的唯一入口：分配的角色必须属于该租户，且层级（scope）与挂载位置一致。
//! - 引用的租户 / 团队 / 角色 / 用户不存在或不在本租户 → `NotFound`（与越权同语义，防探测）；
//!   违反保护规则 → `AppError::Org`（4701–4707）；入参不合法 → `AppError::Invalid`。
use super::perms::{self, PermKind, RoleScope};
use super::{GrantsBook, db_err};
use chrono::{DateTime, Utc};
use db_entities::{role_permissions, roles, team_members};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use util::{AppError, AppResult, ErrorCode};
use uuid::Uuid;

/// 每个租户的默认团队名（存量迁移回填同名；首个管理员的团队管理员身份落在这里）。
pub const DEFAULT_TEAM_NAME: &str = "默认团队";

/// 内置租户名锚（批③ QA 格④ P1-E/P1-F：内置租户保护）。admin-cli bootstrap 播种
/// 的租户名（桌面配对播 `local` 不在保护面）；改名同名校验维护全局唯一，故名字
/// 即身份锚。停用/删除在端点层显式拒绝（4706 BUILTIN_TENANT_PROTECTED）。
pub const BUILTIN_TENANT_NAME: &str = "default";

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

/// 派生成员行（QA-DEF-P3-RBAC 派生视图：各团队成员并集 + 行内来源团队标注；
/// add/remove 退役——成员管理统一归团队页）。
#[derive(Debug, Clone)]
pub struct DerivedMemberRow {
    pub user_id: Uuid,
    pub username: Option<String>,
    pub display_name: String,
    pub team_id: Uuid,
    pub team_name: String,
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
    /// 团队锚（E 件归属标注 ③）：Some = 锚定该团队的角色（仅该团队可挂）；
    /// None = 租户全域（存量语义，任意团队可挂）
    pub team_id: Option<Uuid>,
    pub builtin: bool,
    pub menu_perms: Vec<String>,
    pub resource_perms: Vec<String>,
}

pub struct TenantTeamService {
    db: db_core::Database,
    book: Arc<GrantsBook>,
    /// 批量会话硬删的 native 派生行清理钩子（A2）：由 server-core 在 native 内核
    /// 开启时注入；`None`（默认）= 批删行为与 main 完全一致。
    batch_purge: std::sync::RwLock<Option<Arc<dyn db_core::SessionBatchPurgeListener>>>,
}

impl TenantTeamService {
    pub fn new(db: db_core::Database, book: Arc<GrantsBook>) -> Self {
        Self {
            db,
            book,
            batch_purge: std::sync::RwLock::new(None),
        }
    }

    /// 注入/移除批量会话硬删清理钩子（幂等；native 内核关闭时调 `None`）。
    pub fn set_session_batch_purge_listener(
        &self,
        listener: Option<Arc<dyn db_core::SessionBatchPurgeListener>>,
    ) {
        *self
            .batch_purge
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
    }

    fn batch_purge_listener(&self) -> Option<Arc<dyn db_core::SessionBatchPurgeListener>> {
        self.batch_purge
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
            // QA-DEF-P3-RBAC 派生模型自举锚：创建者恒为租户管理员（admin None
            // = 空租户占位，创建后经 grant_tenant_admin 落位）
            created_by: Set(admin.as_ref().map(|(user, _)| *user)),
            created_at: Set(chrono::Utc::now()),

            status: Set(1),
        };
        let txn = conn.begin().await.map_err(db_err)?;
        let result = async {
            let tenant = tenant.insert(&txn).await.map_err(db_err)?;
            perms::seed_perm_items(&txn).await?;
            seed_builtin_roles(&txn, tenant.id).await?;
            // 派生模型：管理员身份经 created_by 派生，无租户成员行可写；但成员
            // 归属一律落团队——管理员仍需默认团队 + 团队管理员行（否则租户无任何
            // 团队，any_admin 无属主可取、派生成员视图为空）。
            if let Some((user_id, actor)) = admin {
                assert_active_user(&txn, user_id).await?;
                let team = match find_team_by_name(&txn, tenant.id, DEFAULT_TEAM_NAME).await? {
                    Some(team) => team,
                    None => insert_team(&txn, tenant.id, DEFAULT_TEAM_NAME, user_id).await?,
                };
                let team_admin = role_by_code(&txn, tenant.id, perms::TEAM_ADMIN).await?;
                insert_team_member(&txn, team.id, user_id, team_admin.id, actor).await?;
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
            seed_builtin_roles(&txn, tenant_id).await?;
            // 派生模型：管理员身份经 tenants.created_by 派生——引导落位 = 默认
            // 团队 + 团队管理员团队成员行（无租户成员行可写）
            let team = match find_team_by_name(&txn, tenant_id, DEFAULT_TEAM_NAME).await? {
                Some(team) => team,
                None => insert_team(&txn, tenant_id, DEFAULT_TEAM_NAME, actor).await?,
            };
            let team_admin = role_by_code(&txn, tenant_id, perms::TEAM_ADMIN).await?;
            insert_team_member(&txn, team.id, user_id, team_admin.id, actor).await?;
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

    /// 删除租户（2026-12-20 owner 裁定：硬删）：行级删除 + 归属链派生数据级联全清。
    /// 无 archived 行残留；停用（status=0）与删除自此正交——停用保行可恢复，删除
    /// 不可逆。清理顺序按外键拓扑子表先行（Restrict 链：sessions→teams、
    /// providers/skills/mcp→teams、sessions→projects、team_members→roles、
    /// sessions fork 自引用）；无 FK 的旁表（events/pending/boards/launches 等）
    /// 显式同清。audit_logs 为 append-only 审计历史（FK 豁免②），有意保留。
    /// 返回值 = 被清理租户的关联用户集（团队成员 ∪ 创建者锚）——调用方在落库后
    /// 逐用户失效判定缓存（本方法内部不失效：行删后再查集为空）。
    pub async fn delete_tenant(&self, tenant_id: Uuid) -> AppResult<Vec<Uuid>> {
        let affected = self.tenant_affected_users(tenant_id).await?;
        // A2：批删前收集将删会话并交 native 清理桥（取消非终态 run、预占终态跳过标记
        // ——不做不可逆物理删，业务事务仍可能回滚）。钩子 Err 即中止整批删除
        //（业务侧一行未删、可安全重试）。
        let doomed = self.tenant_session_ids(tenant_id).await?;
        if let Some(l) = self.batch_purge_listener() {
            l.before_batch_purge(&doomed).await?;
        }
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        let result = async {
            // UUID 以绑定参数下发（SQLite 侧 uuid 列是 16 字节 blob——文本字面量
            // 比较恒不命中；其余派生条件一律列对列子查询，方言中性）。占位符经
            // db-core::dialect::build_stmt 按方言下发（NEW-2 同族收口：裸 `?` 经
            // from_sql_and_values 原样进 PG → syntax error；`{0}` 复用标记三方言
            // 等价——PG `$1` 复用 / SQLite `?1` 复用 / MySQL `?` 展开重复登记）。
            let backend = txn.get_database_backend();
            let t = sea_orm::Value::Uuid(Some(tenant_id));
            async fn exec<C: sea_orm::ConnectionTrait>(
                txn: &C,
                backend: sea_orm::DatabaseBackend,
                sql: &str,
                tenant: &sea_orm::Value,
            ) -> Result<(), util::AppError> {
                txn.execute_raw(db_core::dialect::build_stmt(
                    backend,
                    sql,
                    std::slice::from_ref(tenant),
                ))
                .await
                .map(|_| ())
                .map_err(db_err)
            }
            // ① 会话旁表（无 FK）：事件/租约/审批等待/投递/子代理派生
            exec(
                &txn,
                backend,
                "DELETE FROM session_events WHERE session_id IN \
                 (SELECT id FROM sessions WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            // P4 起 session_assignments 停写（表保留只读供回滚）——本 DELETE 保留
            // 用于清理历史遗留行（无新写入依赖）
            exec(
                &txn,
                backend,
                "DELETE FROM session_assignments WHERE session_id IN \
                 (SELECT id FROM sessions WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM approval_pending WHERE tenant_id = {0} OR session_id IN \
                 (SELECT id FROM sessions WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM pending_injections WHERE session_id IN \
                 (SELECT id FROM sessions WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM subagent_launches WHERE tenant_id = {0} OR parent_session_id IN \
                 (SELECT id FROM sessions WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            // ② board 族（boards→channels/posts FK Cascade，显式子表先行保三方言一致）
            exec(
                &txn,
                backend,
                "DELETE FROM board_posts WHERE board_id IN \
                 (SELECT board_id FROM boards WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM board_channels WHERE board_id IN \
                 (SELECT board_id FROM boards WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM boards WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            // ③ 会话本体：fork 自引用 Restrict——子（fork）行先行，再清父行
            //（goals 随 sessions FK Cascade；attachments.session_id SetNull；
            // llm_models.model_id 会话侧 SetNull 不受阻）
            exec(
                &txn,
                backend,
                "DELETE FROM sessions WHERE tenant_id = {0} AND fork_session_id IS NOT NULL",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM sessions WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            // ④ 审批/壳规则/附件/授权关系（本租户行全清；grants.creator→users
            // Restrict 只约束删用户，删授权行自身不受阻）
            exec(
                &txn,
                backend,
                "DELETE FROM approval_rules WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM shell_rules WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM attachments WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM grants WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            // ⑤ 资源表：插件（team 归属）→ 模型 → 供应商 → MCP → skill（team Restrict）
            exec(
                &txn,
                backend,
                "DELETE FROM plugins WHERE team_id IN \
                 (SELECT id FROM teams WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM llm_models WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM llm_providers WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM mcp_servers WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM skills WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            // ⑥ 组织结构：成员行（role Restrict 先清）→ 项目（session 已清）→
            // 团队（sessions/providers/skills/mcp/projects 均已清）→ 角色权限 → 角色
            exec(
                &txn,
                backend,
                "DELETE FROM team_members WHERE team_id IN \
                 (SELECT id FROM teams WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(
                &txn,
                backend,
                "DELETE FROM projects WHERE tenant_id = {0}",
                &t,
            )
            .await?;
            exec(&txn, backend, "DELETE FROM teams WHERE tenant_id = {0}", &t).await?;
            exec(
                &txn,
                backend,
                "DELETE FROM role_permissions WHERE role_id IN \
                 (SELECT id FROM roles WHERE tenant_id = {0})",
                &t,
            )
            .await?;
            exec(&txn, backend, "DELETE FROM roles WHERE tenant_id = {0}", &t).await?;
            // ⑦ 租户行本体
            exec(&txn, backend, "DELETE FROM tenants WHERE id = {0}", &t).await?;
            Ok(())
        }
        .await;
        finish(txn, result).await?;
        // A2：批删提交后物理清理 native 派生行（会话行已物理删除）。失败仅告警
        // ——不回滚已提交的删除，残留行由 native GC / 对账兜底。
        if let Some(l) = self.batch_purge_listener()
            && let Err(e) = l.after_batch_purge(&doomed).await
        {
            tracing::warn!(
                tenant_id = %tenant_id,
                error = %e,
                "租户批删 native 后置派生清理告警（业务删除已提交）"
            );
        }
        Ok(affected)
    }

    /// 批删将物理删除的会话清单 `(tenant_id, session_id)`（A2 清理桥入参）。
    async fn tenant_session_ids(&self, tenant_id: Uuid) -> AppResult<Vec<(Uuid, Uuid)>> {
        let rows = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|m| (m.tenant_id, m.id))
            .collect::<Vec<_>>())
    }

    /// 租户的关联用户集（团队成员并集 ∪ 创建者锚）——删除/停用前的缓存失效名单。
    async fn tenant_affected_users(&self, tenant_id: Uuid) -> AppResult<Vec<Uuid>> {
        let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let mut users: HashSet<Uuid> = if team_ids.is_empty() {
            HashSet::new()
        } else {
            db_entities::team_members::Entity::find()
                .filter(db_entities::team_members::Column::TeamId.is_in(team_ids))
                .all(self.db.conn())
                .await
                .map_err(db_err)?
                .into_iter()
                .map(|m| m.user_id)
                .collect()
        };
        if let Some(t) = db_entities::tenants::Entity::find_by_id(tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            && let Some(creator) = t.created_by
        {
            users.insert(creator);
        }
        Ok(users.into_iter().collect())
    }

    /// 登录终态门（批③ QA 格②③ P1-A/P2-B；硬删裁定修订）：用户是否仍有「存活」
    /// 租户可入。存活 = status=1（[`super::tenant_is_alive`] 单一事实源；已删租户
    /// 行级消失——成员行随删不经本判定）。两条入臂与判定层 `load_tenant` 同源：
    /// ① created_by 锚（创建者恒租户管理员，覆盖无团队成员行的自举特例）；
    /// ② 团队成员行 → 未归档团队 → 存活租户。
    /// 平台管理员不走本判定（登录路由先查 is_platform_admin 短路）。
    pub async fn has_alive_tenancy(&self, user_id: Uuid) -> AppResult<bool> {
        let creator_alive = db_entities::tenants::Entity::find()
            .filter(db_entities::tenants::Column::CreatedBy.eq(user_id))
            .filter(db_entities::tenants::Column::Status.eq(1))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .is_some();
        if creator_alive {
            return Ok(true);
        }
        let member_team_ids: Vec<Uuid> = db_entities::team_members::Entity::find()
            .filter(db_entities::team_members::Column::UserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|m| m.team_id)
            .collect();
        if member_team_ids.is_empty() {
            return Ok(false);
        }
        let tenant_ids: HashSet<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::Id.is_in(member_team_ids))
            .filter(db_entities::teams::Column::ArchivedAt.is_null())
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.tenant_id)
            .collect();
        if tenant_ids.is_empty() {
            return Ok(false);
        }
        Ok(db_entities::tenants::Entity::find()
            .filter(db_entities::tenants::Column::Id.is_in(tenant_ids))
            .filter(db_entities::tenants::Column::Status.eq(1))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .is_some())
    }

    /// 终态翻转后的判定缓存即时失效（停用/恢复/删除共用；QA 格②③ P1-A/P2-B 的
    /// 即时性面——判定集缓存 30s TTL，不失效则成员侧拒绝/恢复滞后半个 TTL 窗口）。
    /// 覆盖租户全员（团队成员行并集）+ 创建者锚。先提交后失效惯例——调用方须在
    /// 落库之后调用；删除场景行已清、名单须落库前取（见 [`Self::delete_tenant`]）。
    pub async fn invalidate_tenant_users(&self, tenant_id: Uuid) -> AppResult<()> {
        let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let mut users: HashSet<Uuid> = if team_ids.is_empty() {
            HashSet::new()
        } else {
            db_entities::team_members::Entity::find()
                .filter(db_entities::team_members::Column::TeamId.is_in(team_ids))
                .all(self.db.conn())
                .await
                .map_err(db_err)?
                .into_iter()
                .map(|m| m.user_id)
                .collect()
        };
        if let Some(t) = db_entities::tenants::Entity::find_by_id(tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            && let Some(creator) = t.created_by
        {
            users.insert(creator);
        }
        for u in users {
            self.book.invalidate_user(u).await?;
        }
        Ok(())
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

    /// 租户里任一成员（最早加入者优先）——QA-DEF-P3-RBAC 派生模型：成员资格
    /// 一律落团队，「任一管理员」与「任一成员」合一；没有任何成员返回 None。
    /// 给 CLI 导入这类「没有操作人上下文」的写入当属主。
    pub async fn any_admin(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>> {
        let tenant_teams: Vec<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let mut members: Vec<(chrono::DateTime<chrono::Utc>, Uuid)> = Vec::new();
        for team in &tenant_teams {
            members.extend(
                team_members::Entity::find()
                    .filter(team_members::Column::TeamId.eq(*team))
                    .all(self.db.conn())
                    .await
                    .map_err(db_err)?
                    .into_iter()
                    .map(|m| (m.created_at, m.user_id)),
            );
        }
        members.sort();
        Ok(members.first().map(|(_, user)| *user))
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

    /// 全量团队（含归档行，W-NEW-08：`?include_archived=true` 契约——恢复操作
    /// 前端需见归档行；排序与 [`Self::list_teams`] 同口径）。
    pub async fn list_teams_with_archived(
        &self,
        tenant_id: Uuid,
    ) -> AppResult<Vec<db_entities::teams::Model>> {
        db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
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

    /// QA-DEF-P3-RBAC 派生视图（owner 裁定案 2）：本租户有哪些人 = 各团队成员
    /// **并集**（跨团队用户去重），行内携带「来源团队」标注（team_name + 该用户
    /// 在此团队的 role_code）；add/remove 退役——成员管理统一归团队页。
    pub async fn list_tenant_members(&self, tenant_id: Uuid) -> AppResult<Vec<DerivedMemberRow>> {
        let conn = self.db.conn();
        assert_tenant(conn, tenant_id).await?;
        let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .all(conn)
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let mut rows: Vec<DerivedMemberRow> = Vec::new();
        let mut seen_users: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        for team_id in team_ids {
            let Some(team) = db_entities::teams::Entity::find_by_id(team_id)
                .one(conn)
                .await
                .map_err(db_err)?
            else {
                continue;
            };
            let members = team_members::Entity::find()
                .filter(team_members::Column::TeamId.eq(team_id))
                .order_by_asc(team_members::Column::CreatedAt)
                .all(conn)
                .await
                .map_err(db_err)?;
            for tm in members {
                if !seen_users.insert(tm.user_id) {
                    continue; // 跨团队用户去重（首团队先见优先）
                }
                let Some(role) = db_entities::roles::Entity::find_by_id(tm.role_id)
                    .one(conn)
                    .await
                    .map_err(db_err)?
                else {
                    continue; // 脏数据防御（角色行缺失）
                };
                let Some(user) = db_entities::users::Entity::find_by_id(tm.user_id)
                    .one(conn)
                    .await
                    .map_err(db_err)?
                else {
                    continue; // 用户行缺失防御
                };
                rows.push(DerivedMemberRow {
                    user_id: tm.user_id,
                    username: user.username,
                    display_name: user.display_name,
                    team_id,
                    team_name: team.name.clone(),
                    role_code: role.code.clone(),
                    role_name: role.name.clone(),
                    joined_at: tm.created_at,
                });
            }
        }
        Ok(rows)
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
        if team_member_row(conn, team_id, user_id).await?.is_some() {
            return Err(AppError::Invalid("该用户已是本团队成员".into()));
        }
        let role = role_of_tenant(conn, team.tenant_id, role_id).await?;
        require_level(&role, RoleScope::Team)?;
        assert_role_team_anchor(&role, team_id)?;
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
        assert_role_team_anchor(&role, team_id)?;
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
            // QA-DEF-P3-RBAC 派生模型：移除全部团队成员行——租户归属随之派生取消
            // （创建者锚例外：created_by 恒租户管理员，不因团队移除而失权）
            team_members::Entity::delete_many()
                .filter(team_members::Column::UserId.eq(user_id))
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
                team_id: r.team_id,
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
    /// 在该 scope 下可持有。`team_id`（E 件归属标注 ③）仅团队级角色可锚：须为本
    /// 租户团队；租户级角色带锚即拒（两语义互斥）。NULL 锚 = 租户全域（存量语义）。
    pub async fn create_role(
        &self,
        tenant_id: Uuid,
        code: &str,
        name: &str,
        scope: RoleScope,
        perms: &[String],
        team_id: Option<Uuid>,
    ) -> AppResult<RoleRow> {
        let conn = self.db.conn();
        assert_tenant(conn, tenant_id).await?;
        let code = validate_role_code(code)?;
        let name = validate_name(name, "角色显示名")?;
        let perms = validate_role_perms(scope, perms)?;
        match (scope, team_id) {
            (RoleScope::Tenant, Some(_)) => {
                return Err(AppError::Invalid(
                    "租户级角色不可锚定团队（teamId 仅团队级角色可带）".into(),
                ));
            }
            (RoleScope::Team, Some(team)) => {
                team_of_tenant(conn, tenant_id, team).await?;
            }
            _ => {}
        }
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
                team_id: Set(team_id),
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
            team_id,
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

/// 团队锚对齐（E 件归属标注 ③）：锚定团队的角色只能在锚定团队挂载；NULL 锚
/// （租户全域，存量语义）任意团队可挂。判定层 GrantsBook 无需感知锚——约束在
/// 分配面收口，判定链（成员行 → 角色 → 权限集）不变。
fn assert_role_team_anchor(role: &roles::Model, team_id: Uuid) -> AppResult<()> {
    match role.team_id {
        None => Ok(()),
        Some(anchor) if anchor == team_id => Ok(()),
        Some(_) => Err(AppError::Invalid(
            "该角色归属其他团队，不可在本团队挂载".into(),
        )),
    }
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

/// 用户必须存在（软删机制退役——行存在即可）。
async fn assert_active_user<C: ConnectionTrait>(conn: &C, user_id: Uuid) -> AppResult<()> {
    db_entities::users::Entity::find_by_id(user_id)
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

/// 持有该角色的全部用户（QA-DEF-P3-RBAC 派生模型：团队成员行即全集）。
async fn role_holders<C: ConnectionTrait>(conn: &C, role_id: Uuid) -> AppResult<Vec<Uuid>> {
    team_members::Entity::find()
        .select_only()
        .column(team_members::Column::UserId)
        .filter(team_members::Column::RoleId.eq(role_id))
        .into_tuple()
        .all(conn)
        .await
        .map_err(db_err)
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
        archived_at: Set(None), // 归档/恢复特性（非删除语义）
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
        created_at: Set(now),
        updated_at: Set(now),
        workspace: Set(None), // 工作区 provision 元数据（item229 P1）——未预置 NULL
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
            team_id: Set(None),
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
