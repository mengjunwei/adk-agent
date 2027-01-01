//! 授权簿（组织与权限基座 spec §3.3 / §4）：按作用域判定有效权限集、实例级授权
//! （viewer / editor）与 kv 短 TTL 缓存（epoch 失效）。
//!
//! - 权限集按「用户 + 作用域」缓存 30s，变更经 [`GrantsBook::invalidate_user`] 即时失效。
//! - 实例级授权（grants）不走缓存：撤销即时生效，共享面没有旧放行窗口。
//! - 平台管理员对租户/团队资源没有隐式旁路——平台码只看 `is_platform_admin`，其余码
//!   一律来自成员行所挂角色；成员行是权限的唯一入口。
pub mod perms;
pub mod tenant_team;

pub use tenant_team::TenantTeamService;

use perms::{PermScope, RoleScope, def};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::collections::HashSet;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

const CACHE_TTL_SECS: u64 = 30;
/// epoch 键 TTL（24h）：单用户仅一条内存记录，成本可忽略；远长于判定键 30s TTL，
/// epoch 不回落即旧代判定键必先于 epoch 键过期，彻底消除代号复活窗口。
const EPOCH_TTL_SECS: u64 = 24 * 3600;

/// `grants.subject_type` 取值：本引擎只产生、只认 user(1)。
/// （item 316 G7：http-api 的 S1 协作臂 `R` SQL 镜像复用同一常量，防字面量漂移。）
pub const SUBJECT_TYPE_USER: i16 = 1;

/// 实例级授权关系：可查看（含被共享资源的读路径）。
pub const RELATION_VIEWER: &str = "viewer";
/// 实例级授权关系：可修改（蕴含 viewer）。
pub const RELATION_EDITOR: &str = "editor";

const VIEWER_RANK: u8 = 1;
const EDITOR_RANK: u8 = 2;

/// DB 错误统一映射（authn/db-core 同款先例：私有 fn，细节入 AppError::Database）。
pub(crate) fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 租户终态单一事实源（批③ QA 格②③收口 P1-A/P2-B；2026-12-20 硬删裁定修订）：
/// 存活 = status=1（启用）。软删机制已退役——已删租户行级消失（成员行随删，
/// 判定天然出界），停用（status=0）租户行仍在、由本判定整体出界。停用租户在
/// 判定层对成员整体出界；`tenant_alive`/`load_tenant`/`load_team` 与 http-api
/// 会话上下文共用本判定，不得各自复刻条件。
pub fn tenant_is_alive(t: &db_entities::tenants::Model) -> bool {
    t.status == 1
}

/// 判定作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 平台：权限集 = 平台码全集（仅平台管理员），其余码不在平台作用域判定。
    Platform,
    /// 租户：用户在该租户的成员行所挂角色的权限集。
    Tenant(Uuid),
    /// 团队：团队角色权限集 ∪ 所在租户的租户级角色权限集，且只取团队级码。
    Team(Uuid),
}

impl Scope {
    fn key(self) -> String {
        match self {
            Self::Platform => "platform".to_string(),
            Self::Tenant(id) => format!("tenant:{id}"),
            Self::Team(id) => format!("team:{id}"),
        }
    }
}

/// 团队准入结果。
#[derive(Debug, Clone)]
pub struct TeamAccess {
    /// 团队所属租户（调用方的租户上下文由团队反查得出，不信任请求体）。
    pub tenant_id: Uuid,
    /// 团队作用域内的有效权限集。
    pub perms: Arc<HashSet<String>>,
    /// false = 经租户级角色进入（持团队级码的租户管理员等），不是团队成员。
    pub is_member: bool,
}

/// 作用域判定结果——缓存值的内存形态。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopeState {
    tenant_id: Uuid,
    is_member: bool,
    perms: Arc<HashSet<String>>,
}

/// 缓存值编码（行式，无 serde 依赖）：首行 `none` = 不在该作用域内；否则
/// `some` / 租户 id / 是否成员 / 逐行权限码。
fn encode(state: Option<&ScopeState>) -> String {
    let Some(s) = state else {
        return "none".to_string();
    };
    let mut codes: Vec<&str> = s.perms.iter().map(String::as_str).collect();
    codes.sort_unstable();
    format!(
        "some\n{}\n{}\n{}",
        s.tenant_id,
        u8::from(s.is_member),
        codes.join("\n")
    )
}

/// 解码缓存值：外层 None = 值损坏（视同未命中）。
fn decode(value: &str) -> Option<Option<ScopeState>> {
    let mut lines = value.lines();
    match lines.next()? {
        "none" => Some(None),
        "some" => {
            let tenant_id = lines.next()?.parse().ok()?;
            let is_member = match lines.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            Some(Some(ScopeState {
                tenant_id,
                is_member,
                perms: Arc::new(lines.map(str::to_owned).collect()),
            }))
        }
        _ => None,
    }
}

/// 关系强度：viewer(1) < editor(2)；其余取值非法。
fn relation_rank(relation: &str) -> AppResult<u8> {
    match relation {
        RELATION_VIEWER => Ok(VIEWER_RANK),
        RELATION_EDITOR => Ok(EDITOR_RANK),
        other => Err(AppError::Invalid(format!(
            "未知 relation：{other}（合法值 viewer/editor）"
        ))),
    }
}

fn relation_name(rank: u8) -> &'static str {
    if rank == EDITOR_RANK {
        RELATION_EDITOR
    } else {
        RELATION_VIEWER
    }
}

pub struct GrantsBook {
    db: db_core::Database,
    cache: Arc<dyn kv_core::Cache<String, String>>,
}

impl GrantsBook {
    pub fn new(db: db_core::Database, cache: Arc<dyn kv_core::Cache<String, String>>) -> Self {
        Self { db, cache }
    }

    /// 测试/装配可达连接（领域内部使用同一连接）。
    pub fn conn(&self) -> &sea_orm::DatabaseConnection {
        self.db.conn()
    }

    /// 作用域内的有效权限集（不在该作用域内 = 空集）。
    pub async fn effective_perms(
        &self,
        user_id: Uuid,
        is_platform_admin: bool,
        scope: &Scope,
    ) -> AppResult<Arc<HashSet<String>>> {
        Ok(self
            .scope_state(user_id, is_platform_admin, scope)
            .await?
            .map(|s| s.perms)
            .unwrap_or_default())
    }

    /// 判定链：① 平台码——`is_platform_admin` 为真即通过，否则恒拒；② 租户作用域——
    /// 成员行所挂角色的权限集；③ 团队作用域——团队角色 ∪ 租户级角色；④ 默认拒绝。
    /// 目录外的码一律拒绝。
    pub async fn has_perm(
        &self,
        user_id: Uuid,
        is_platform_admin: bool,
        scope: &Scope,
        code: &str,
    ) -> AppResult<bool> {
        match def(code) {
            None => Ok(false),
            Some(d) if d.scope == PermScope::Platform => Ok(is_platform_admin),
            Some(_) => Ok(self
                .effective_perms(user_id, is_platform_admin, scope)
                .await?
                .contains(code)),
        }
    }

    /// 团队准入：None = 团队不存在 / 已归档 / 用户不在其中（非成员，且租户级角色
    /// 未授予任何团队级码）。
    pub async fn team_access(&self, user_id: Uuid, team_id: Uuid) -> AppResult<Option<TeamAccess>> {
        Ok(self
            .scope_state(user_id, false, &Scope::Team(team_id))
            .await?
            .map(|s| TeamAccess {
                tenant_id: s.tenant_id,
                perms: s.perms,
                is_member: s.is_member,
            }))
    }

    /// 租户准入：None = 不是该租户成员（含租户已停用——终态租户成员整体
    /// 出界，防探测与不存在同语义；已删租户行级消失，同为 None）。
    pub async fn tenant_access(
        &self,
        user_id: Uuid,
        tenant_id: Uuid,
    ) -> AppResult<Option<Arc<HashSet<String>>>> {
        Ok(self
            .scope_state(user_id, false, &Scope::Tenant(tenant_id))
            .await?
            .map(|s| s.perms))
    }

    /// 租户终态直查（批③ QA 格②③收口；不走 30s 判定缓存——终态翻转经
    /// `TenantTeamService::invalidate_tenant_users` 即时失效缓存，本直查面供
    /// 会话上下文等不经 scope_state 的调用点）。
    pub async fn tenant_alive(&self, tenant_id: Uuid) -> AppResult<bool> {
        Ok(db_entities::tenants::Entity::find_by_id(tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .is_some_and(|t| tenant_is_alive(&t)))
    }

    /// 过渡适配（路由切换到团队上下文之前的旧调用面）：租户上下文判定。平台码暂以
    /// `users.is_platform_admin` 充当平台管理员标记；团队级角色在租户上下文下不生效。
    pub async fn has_perm_in_tenant(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        code: &str,
    ) -> AppResult<bool> {
        let is_platform_admin = db_entities::users::Entity::find_by_id(user_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .is_some_and(|u| u.is_platform_admin);
        self.has_perm(user_id, is_platform_admin, &Scope::Tenant(tenant_id), code)
            .await
    }

    /// 实例级授权判定：被授权人持有**不弱于** `relation` 的授权即通过（editor 满足
    /// viewer 要求）。每次直查 DB。
    pub async fn check(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
        relation: &str,
    ) -> AppResult<bool> {
        let required = relation_rank(relation)?;
        Ok(self
            .held_relation_rank(tenant_id, user_id, resource_type, resource_id)
            .await?
            .is_some_and(|held| held >= required))
    }

    /// 被授权人对某资源持有的关系（editor 优先）；无授权返回 None。
    pub async fn user_relation(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
    ) -> AppResult<Option<String>> {
        Ok(self
            .held_relation_rank(tenant_id, user_id, resource_type, resource_id)
            .await?
            .map(|rank| relation_name(rank).to_string()))
    }

    async fn held_relation_rank(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
    ) -> AppResult<Option<u8>> {
        use db_entities::grants::Column as C;
        let strongest = db_entities::grants::Entity::find()
            .filter(C::TenantId.eq(tenant_id))
            .filter(C::SubjectType.eq(SUBJECT_TYPE_USER))
            .filter(C::SubjectId.eq(user_id))
            .filter(C::ResourceType.eq(resource_type))
            .filter(C::ResourceId.eq(resource_id))
            .filter(C::Relation.is_in([RELATION_VIEWER, RELATION_EDITOR]))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .max_by(|a, b| (a.relation == RELATION_EDITOR).cmp(&(b.relation == RELATION_EDITOR)));
        Ok(strongest.map(|g| relation_rank(&g.relation).unwrap_or(VIEWER_RANK)))
    }

    /// 写入一条 user → resource 的授权行（grants 六列 UNIQUE 由迁移建）。
    pub async fn grant(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
        relation: &str,
        created_by: Uuid,
    ) -> AppResult<Uuid> {
        relation_rank(relation)?;
        if resource_type.trim().is_empty() || resource_type.len() > 32 {
            return Err(AppError::Invalid("resource_type 长度须在 1..=32".into()));
        }
        let id = Uuid::now_v7();
        db_entities::grants::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            subject_type: Set(SUBJECT_TYPE_USER),
            subject_id: Set(user_id),
            resource_type: Set(resource_type.into()),
            resource_id: Set(resource_id),
            relation: Set(relation.into()),
            created_by: Set(created_by),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        Ok(id)
    }

    /// 删除授权行（按租户收窄）。实例级判定不走缓存，删除即生效。
    pub async fn revoke(&self, tenant_id: Uuid, grant_id: Uuid) -> AppResult<()> {
        db_entities::grants::Entity::delete_by_id(grant_id)
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// 某资源的全部 user 授权行（按租户收窄；共享管理面用）。
    pub async fn grants_for(
        &self,
        tenant_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
    ) -> AppResult<Vec<db_entities::grants::Model>> {
        use db_entities::grants::Column as C;
        db_entities::grants::Entity::find()
            .filter(C::TenantId.eq(tenant_id))
            .filter(C::SubjectType.eq(SUBJECT_TYPE_USER))
            .filter(C::ResourceType.eq(resource_type))
            .filter(C::ResourceId.eq(resource_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }

    /// 显式失效某用户的权限集缓存（成员、角色分配变更后由组织管理服务调用）。
    /// 须在变更**落库之后**调用（先提交后失效）：读到新 epoch 的请求必然读到新数据。
    /// 契约 Cache 只有 get/set_with_ttl（无逐键删除），失效经 epoch 递增实现：
    /// 判定键嵌入 epoch，invalidate 仅把 epoch+1 写回——旧键 30s TTL 自然过期。
    /// epoch 键 TTL 24h：远长于判定键 30s TTL，epoch 回落（键过期）不可能早于
    /// 旧代判定键消亡，无代号复活窗口。
    pub async fn invalidate_user(&self, user_id: Uuid) -> AppResult<()> {
        let idx = format!("authz-epoch:{user_id}");
        let next = self.user_epoch(user_id).await + 1;
        self.cache
            .set_with_ttl(
                idx,
                next.to_string(),
                std::time::Duration::from_secs(EPOCH_TTL_SECS),
            )
            .await
            .ok();
        Ok(())
    }

    /// 读取用户当前判定缓存 epoch（缺省 0）。
    async fn user_epoch(&self, user_id: Uuid) -> u64 {
        let idx = format!("authz-epoch:{user_id}");
        self.cache
            .get(&idx)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    /// 取作用域判定结果：平台作用域是 `is_platform_admin` 的纯函数；其余先查缓存
    /// （键嵌 epoch），未命中回源并回填——「不在作用域内」同样回填，外部反复探测
    /// 不至于每次打库。
    async fn scope_state(
        &self,
        user_id: Uuid,
        is_platform_admin: bool,
        scope: &Scope,
    ) -> AppResult<Option<ScopeState>> {
        let epoch = self.user_epoch(user_id).await;
        let key = format!("authz:perms:{epoch}:{}:{user_id}", scope.key());
        if let Ok(Some(hit)) = self.cache.get(&key).await
            && let Some(cached) = decode(&hit)
        {
            return Ok(cached);
        }
        let state = match scope {
            Scope::Platform => return Ok(Some(platform_state(is_platform_admin))),
            Scope::Tenant(tenant_id) => self.load_tenant(user_id, *tenant_id).await?,
            Scope::Team(team_id) => self.load_team(user_id, *team_id).await?,
        };
        self.cache
            .set_with_ttl(
                key,
                encode(state.as_ref()),
                std::time::Duration::from_secs(CACHE_TTL_SECS),
            )
            .await
            .ok();
        Ok(state)
    }

    /// QA-DEF-P3-RBAC 派生模型（owner 定案：成员归属一律落团队）：用户∈租户 ⇔
    /// ∈该租户至少一个团队。创建者恒为租户管理员（tenants.created_by 派生——
    /// 自举特例显式章节，首团队创建入口鉴权依赖此判定）；派通成员租户作用域码
    /// 为空集（团队级码在团队视图生效——普通成员不需要租户管理菜单）。
    async fn load_tenant(&self, user_id: Uuid, tenant_id: Uuid) -> AppResult<Option<ScopeState>> {
        use sea_orm::QueryFilter;
        let Some(tenant) = db_entities::tenants::Entity::find_by_id(tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
        else {
            return Ok(None);
        };
        // 终态门（批③ QA 格②③ P1-A/P2-B；硬删裁定后 = 停用 status=0）：停用租户
        // 对成员/创建者一律出界（None=不在作用域内，404 防探测与团队归档同口径）。
        // 平台管理员不经本判定（平台作用域是 is_platform_admin 纯函数），停用租户
        // 仍可经平台端点恢复。已删租户行级消失（成员行随删），不经本分支。
        if !tenant_is_alive(&tenant) {
            return Ok(None);
        }
        let team_ids: Vec<Uuid> = db_entities::teams::Entity::find()
            .filter(db_entities::teams::Column::TenantId.eq(tenant_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|t| t.id)
            .collect();
        let derived_member = if team_ids.is_empty() {
            false
        } else {
            db_entities::team_members::Entity::find()
                .filter(db_entities::team_members::Column::UserId.eq(user_id))
                .filter(db_entities::team_members::Column::TeamId.is_in(team_ids))
                .one(self.db.conn())
                .await
                .map_err(db_err)?
                .is_some()
        };
        let is_creator = tenant.created_by.as_ref() == Some(&user_id);
        if !derived_member && !is_creator {
            return Ok(None);
        }
        let perms = if is_creator {
            let Some(admin_role) = db_entities::roles::Entity::find()
                .filter(db_entities::roles::Column::TenantId.eq(tenant_id))
                .filter(db_entities::roles::Column::Code.eq("tenant_admin"))
                .one(self.db.conn())
                .await
                .map_err(db_err)?
            else {
                return Ok(Some(ScopeState {
                    tenant_id,
                    is_member: true,
                    perms: Arc::new(HashSet::new()),
                }));
            };
            self.role_codes(tenant_id, admin_role.id, RoleScope::Tenant)
                .await?
        } else {
            HashSet::new()
        };
        Ok(Some(ScopeState {
            tenant_id,
            is_member: true,
            perms: Arc::new(perms),
        }))
    }

    async fn load_team(&self, user_id: Uuid, team_id: Uuid) -> AppResult<Option<ScopeState>> {
        let Some(team) = db_entities::teams::Entity::find_by_id(team_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
        else {
            return Ok(None);
        };
        if team.archived_at.is_some() {
            return Ok(None);
        }
        // 终态门（批③ QA 格②③ P1-A/P2-B）：父租户停用 → 团队作用域一并出界
        // （成员归属经团队派生，租户终态必须拦在团队视图之前——否则团队级码仍可
        // 经 /api/teams/{id}/* 旁路存活租户的拒绝语义。已删租户行级消失，不经本分支）
        let tenant_alive = db_entities::tenants::Entity::find_by_id(team.tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .is_some_and(|t| tenant_is_alive(&t));
        if !tenant_alive {
            return Ok(None);
        }
        let mut perms = HashSet::new();
        let mut is_member = false;
        if let Some(m) = db_entities::team_members::Entity::find_by_id((team_id, user_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
        {
            is_member = true;
            perms.extend(
                self.role_codes(team.tenant_id, m.role_id, RoleScope::Team)
                    .await?,
            );
        }
        // QA-DEF-P3-RBAC 派生模型：租户级角色码并入改为**租户创建者派生**（原
        // tenant_members 查表废除——成员归属一律落团队）。创建者（tenants
        // .created_by）恒租户管理员，其租户角色持有的团队级码对本团队生效；
        // 派通成员的团队级码来自其团队角色，租户作用域码在团队视图按 scope 过滤。
        let tenant_creator = db_entities::tenants::Entity::find_by_id(team.tenant_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .map(|t| t.created_by)
            .unwrap_or(None);
        if Some(user_id) == tenant_creator
            && let Some(admin_role) = db_entities::roles::Entity::find()
                .filter(db_entities::roles::Column::TenantId.eq(team.tenant_id))
                .filter(db_entities::roles::Column::Code.eq("tenant_admin"))
                .one(self.db.conn())
                .await
                .map_err(db_err)?
        {
            // 角色自身 scope 为租户级（层级核对按角色挂载位置，非视图作用域）；
            // 团队视图需要的团队级码由下方 retain 过滤。
            perms.extend(
                self.role_codes(team.tenant_id, admin_role.id, RoleScope::Tenant)
                    .await?,
            );
        }
        // 团队作用域只认团队级码（租户级角色持有的团队码对该租户下每个团队生效）
        perms.retain(|c| def(c).is_some_and(|d| d.scope == PermScope::Team));
        if !is_member && perms.is_empty() {
            return Ok(None);
        }
        Ok(Some(ScopeState {
            tenant_id: team.tenant_id,
            is_member,
            perms: Arc::new(perms),
        }))
    }

    /// 角色的权限码，按租户收窄并核对挂载层级。他租户的角色、层级与挂载位置不符的
    /// 角色（团队级角色挂到租户成员行等）一律返回空集；目录外的历史码不计入。
    async fn role_codes(
        &self,
        tenant_id: Uuid,
        role_id: Uuid,
        level: RoleScope,
    ) -> AppResult<HashSet<String>> {
        let role = db_entities::roles::Entity::find_by_id(role_id)
            .filter(db_entities::roles::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if role.and_then(|r| RoleScope::from_code(r.scope)) != Some(level) {
            return Ok(HashSet::new());
        }
        Ok(db_entities::role_permissions::Entity::find()
            .filter(db_entities::role_permissions::Column::RoleId.eq(role_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .filter(|p| def(&p.perm_code).is_some())
            .map(|p| p.perm_code)
            .collect())
    }
}

fn platform_state(is_platform_admin: bool) -> ScopeState {
    let perms = if is_platform_admin {
        perms::CATALOG
            .iter()
            .filter(|d| d.scope == PermScope::Platform)
            .map(|d| d.code.to_string())
            .collect()
    } else {
        HashSet::new()
    };
    ScopeState {
        tenant_id: Uuid::nil(),
        is_member: is_platform_admin,
        perms: Arc::new(perms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(is_member: bool, codes: &[&str]) -> ScopeState {
        ScopeState {
            tenant_id: Uuid::now_v7(),
            is_member,
            perms: Arc::new(codes.iter().map(|c| c.to_string()).collect()),
        }
    }

    fn decode_ok(value: &str) -> Option<ScopeState> {
        match decode(value) {
            Some(inner) => inner,
            None => panic!("合法缓存值必须可解码：{value:?}"),
        }
    }

    /// 编码往返：权限集与顺序无关地还原；「不在作用域内」与「空权限集的成员」是两种
    /// 状态，不得混淆。
    #[test]
    fn scope_state_codec_roundtrips() {
        let s = state(true, &["provider:read", "session:create"]);
        let back = decode_ok(&encode(Some(&s))).unwrap_or_else(|| panic!("成员状态不得编成 none"));
        assert_eq!(back, s);

        let empty_member = state(true, &[]);
        let back = decode_ok(&encode(Some(&empty_member)))
            .unwrap_or_else(|| panic!("空权限集成员不得编成 none"));
        assert!(back.is_member);
        assert!(back.perms.is_empty());

        let guest = state(false, &["provider:read"]);
        let back =
            decode_ok(&encode(Some(&guest))).unwrap_or_else(|| panic!("非成员准入不得编成 none"));
        assert!(!back.is_member);

        assert!(
            decode_ok(&encode(None)).is_none(),
            "none 必须还原为不在作用域内"
        );
    }

    /// 损坏的缓存值视同未命中，而不是被解析成某个状态。
    #[test]
    fn corrupt_cache_value_decodes_to_miss() {
        let id = Uuid::nil();
        for value in [
            "".to_string(),
            "garbage".to_string(),
            "some".to_string(),
            "some\nnot-a-uuid\n1".to_string(),
            format!("some\n{id}\nmaybe\nx"),
            format!("some\n{id}\n2\nx"),
        ] {
            assert_eq!(decode(&value), None, "损坏值 {value:?} 必须判为未命中");
        }
    }
}
