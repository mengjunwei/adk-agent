//! 授权簿：grants 六步判定 + 组织祖孙闭包继承 + kv 短 TTL 缓存。
pub mod perms;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::collections::HashSet;
use std::sync::Arc;
use util::{AppError, AppResult};
use uuid::Uuid;

const CACHE_TTL_SECS: u64 = 30;

/// DB 错误统一映射（authn/db-core 同款先例：私有 fn，细节入 AppError::Database）。
fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// subject_type 字符串 → 库内 SMALLINT（实体契约：1 user / 2 role / 3 org_unit）。
fn subject_type_code(s: &str) -> AppResult<i16> {
    match s {
        "user" => Ok(1),
        "role" => Ok(2),
        "org_unit" => Ok(3),
        other => Err(AppError::Invalid(format!(
            "未知 subject_type：{other}（合法值 user/role/org_unit）"
        ))),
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

    /// 六步判定（设计 §1.2 authz 条目）：
    /// ① 规整参数（relation/resource 归一）② 查短 TTL 缓存 ③ 主体闭包展开（用户 + 组织闭包）
    /// ④ grants 匹配（subject IN 闭包 AND resource AND relation）⑤ 回填缓存 ⑥ 返回结论。
    /// 默认拒绝语义：无 grant 命中即 false。
    pub async fn check(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
        relation: &str,
    ) -> AppResult<bool> {
        // 缓存键嵌入当前 epoch（invalidate 仅递增 epoch，旧键 TTL 自然过期——见 invalidate 注释）
        let epoch = self.user_epoch(tenant_id, user_id).await;
        let key = cache_key(
            epoch,
            tenant_id,
            user_id,
            resource_type,
            resource_id,
            relation,
        );
        if let Ok(Some(hit)) = self.cache.get(&key).await {
            return Ok(hit == "1");
        }
        let closure = self.user_org_closure(tenant_id, user_id).await?;
        let mut subjects: Vec<Uuid> = Vec::with_capacity(closure.len() + 1);
        subjects.push(user_id);
        subjects.extend(closure);
        let rows = db_entities::grants::Entity::find()
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .filter(db_entities::grants::Column::SubjectId.is_in(subjects))
            .filter(db_entities::grants::Column::ResourceType.eq(resource_type))
            .filter(db_entities::grants::Column::ResourceId.eq(resource_id))
            .filter(db_entities::grants::Column::Relation.eq(relation))
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        let ok = !rows.is_empty();
        self.cache
            .set_with_ttl(
                key,
                if ok { "1" } else { "0" }.to_string(),
                std::time::Duration::from_secs(CACHE_TTL_SECS),
            )
            .await
            .ok();
        Ok(ok)
    }

    /// 角色权限链：user_roles -> role_permissions -> perm_code（管理员短路 true）。
    pub async fn has_perm(&self, tenant_id: Uuid, user_id: Uuid, perm: &str) -> AppResult<bool> {
        let user = db_entities::users::Entity::find_by_id(user_id)
            .filter(db_entities::users::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        if user.map(|u| u.is_admin).unwrap_or(false) {
            return Ok(true);
        }
        let roles: Vec<Uuid> = db_entities::user_roles::Entity::find()
            .filter(db_entities::user_roles::Column::UserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|r| r.role_id)
            .collect();
        if roles.is_empty() {
            return Ok(false);
        }
        let hit = db_entities::role_permissions::Entity::find()
            .filter(db_entities::role_permissions::Column::RoleId.is_in(roles))
            .filter(db_entities::role_permissions::Column::PermCode.eq(perm))
            .one(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(hit.is_some())
    }

    /// 组织祖孙闭包：应用层迭代展开（设计规范：禁 PG 专属递归 CTE，三库兼容取舍——
    /// 逐层查 parent_id 直到无新节点；层级深度通常 <10，往返次数可接受）。
    /// 终止条件：`HashSet::insert` 返回 false（节点已在结果集）即不再入 frontier——
    /// 环形数据（parent 回指已访问节点）不会死循环。
    pub async fn user_org_closure(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> AppResult<HashSet<Uuid>> {
        let mut result = HashSet::new();
        let mut frontier: Vec<Uuid> = db_entities::org_unit_members::Entity::find()
            .filter(db_entities::org_unit_members::Column::UserId.eq(user_id))
            .all(self.db.conn())
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|m| m.unit_id)
            .collect();
        result.extend(frontier.iter().copied());
        while !frontier.is_empty() {
            let units = db_entities::org_units::Entity::find()
                .filter(db_entities::org_units::Column::TenantId.eq(tenant_id))
                .filter(db_entities::org_units::Column::Id.is_in(frontier))
                .all(self.db.conn())
                .await
                .map_err(db_err)?;
            let mut next = Vec::new();
            for u in units {
                if let Some(p) = u.parent_id
                    && result.insert(p)
                {
                    next.push(p);
                }
            }
            frontier = next;
        }
        Ok(result)
    }

    /// 写入授权（grants 六列 UNIQUE 由迁移建；签名契约 7 参，超 clippy 默认阈值豁免）。
    #[allow(clippy::too_many_arguments)]
    pub async fn grant(
        &self,
        tenant_id: Uuid,
        subject_type: &str,
        subject_id: Uuid,
        resource_type: &str,
        resource_id: Uuid,
        relation: &str,
        created_by: Uuid,
    ) -> AppResult<Uuid> {
        let id = Uuid::now_v7();
        db_entities::grants::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            subject_type: Set(subject_type_code(subject_type)?),
            subject_id: Set(subject_id),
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

    pub async fn revoke(&self, tenant_id: Uuid, grant_id: Uuid) -> AppResult<()> {
        db_entities::grants::Entity::delete_by_id(grant_id)
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// 显式失效某用户判定缓存（授权变更后由管理端点/bus 失效广播调用）。
    /// 契约 Cache 只有 get/set_with_ttl（无逐键删除），失效经 epoch 递增实现：
    /// check 的缓存键嵌入 epoch，invalidate 仅把 epoch+1 写回——旧键 30s TTL 自然过期。
    /// epoch 键 TTL 取判定键的 2 倍：epoch 回落（键过期）前，旧代判定键必已过期，无复活窗口。
    pub async fn invalidate(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<()> {
        let idx = format!("authz-epoch:{tenant_id}:{user_id}");
        let next = self.user_epoch(tenant_id, user_id).await + 1;
        self.cache
            .set_with_ttl(
                idx,
                next.to_string(),
                std::time::Duration::from_secs(CACHE_TTL_SECS * 2),
            )
            .await
            .ok();
        Ok(())
    }

    /// 读取用户当前判定缓存 epoch（缺省 0）。
    async fn user_epoch(&self, tenant_id: Uuid, user_id: Uuid) -> u64 {
        let idx = format!("authz-epoch:{tenant_id}:{user_id}");
        self.cache
            .get(&idx)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    /// 测试辅助：直删 DB 授权行（模拟外部变更，验证缓存效果）。
    pub async fn delete_grant_rows_for_test(
        &self,
        tenant_id: Uuid,
        resource_id: Uuid,
    ) -> AppResult<()> {
        db_entities::grants::Entity::delete_many()
            .filter(db_entities::grants::Column::TenantId.eq(tenant_id))
            .filter(db_entities::grants::Column::ResourceId.eq(resource_id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(())
    }
}

fn cache_key(epoch: u64, tenant: Uuid, user: Uuid, rt: &str, rid: Uuid, relation: &str) -> String {
    format!("authz:{epoch}:{tenant}:{user}:{rt}:{rid}:{relation}")
}
