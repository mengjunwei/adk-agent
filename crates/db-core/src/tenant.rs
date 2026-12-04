//! TenantScope 查询网关（设计 §2.1 规范 4）。
//! SeaORM 2.0 无全局查询过滤器（QueryFilter 仅逐查询条件），本模块是自研
//! Repository 网关：域 crate 只经本网关访问实体，禁止直接 `Entity::find()`
//! （CI 配合 clippy/脚本断言，见第 6 份计划的分层断言任务）。
use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, IntoActiveModel, PrimaryKeyTrait, QueryFilter,
};
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::Database;

/// 实体声明的租户作用域元数据（db-entities 每个业务实体实现一次；
/// 无 tenant_id 的纯关联表经上级表 join 过滤，不实现本 trait）。
pub trait TenantScoped: EntityTrait {
    /// tenant_id 列（规范 4：显式列，兼作 L3 分片键）
    fn tenant_column() -> Self::Column;
    /// 软删过滤列（None = 表无软删语义）
    fn soft_delete_column() -> Option<Self::Column>;
}

/// 租户作用域网关：所有实体访问的统一入口。
pub struct TenantScope<'a> {
    db: &'a Database,
    tenant_id: Uuid,
}

impl Database {
    /// 网关入口（契约签名见任务 Interfaces）。
    pub fn tenant_scope(&self, tenant_id: Uuid) -> TenantScope<'_> {
        TenantScope::new(self, tenant_id)
    }
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

impl TenantScope<'_> {
    pub(crate) fn new(db: &Database, tenant_id: Uuid) -> TenantScope<'_> {
        TenantScope { db, tenant_id }
    }

    /// 查询入口：注入 tenant_id 等值 + 软删 is_null；返回 Select 供域层
    /// 链式 order_by/paginate/filter（附加过滤仍是普通条件，不破坏注入）。
    pub fn find<E: TenantScoped>(&self) -> Select<E> {
        let mut q = E::find().filter(E::tenant_column().eq(self.tenant_id));
        if let Some(col) = E::soft_delete_column() {
            q = q.filter(col.is_null());
        }
        q
    }

    /// 回收站视图：仅 tenant 注入，不过滤软删行。
    pub fn find_including_deleted<E: TenantScoped>(&self) -> Select<E> {
        E::find().filter(E::tenant_column().eq(self.tenant_id))
    }

    /// 主键点查（tenant + id + 软删），走读池；跨租户命中返回 None（防探测合并）。
    /// 泛型约束要求主键值为 Uuid（规范 2：全表 UUIDv7 主键，不含复合主键关联表）。
    pub async fn find_by_id<E>(&self, id: Uuid) -> AppResult<Option<E::Model>>
    where
        E: TenantScoped,
        <E::PrimaryKey as PrimaryKeyTrait>::ValueType: From<Uuid>,
    {
        let mut q = E::find_by_id(id).filter(E::tenant_column().eq(self.tenant_id));
        if let Some(col) = E::soft_delete_column() {
            q = q.filter(col.is_null());
        }
        q.one(self.db.read_conn()).await.map_err(db_err)
    }

    /// 插入（走写池）。tenant_id 的一致性由实体 ActiveModel 构造方保证
    /// （写入时随上级实体带入，规范 4 注释）。
    pub async fn insert<A>(&self, model: A) -> AppResult<<A::Entity as EntityTrait>::Model>
    where
        A: ActiveModelTrait + ActiveModelBehavior + Send,
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A> + Sync,
    {
        model.insert(self.db.conn()).await.map_err(db_err)
    }

    /// 按主键删除（先经本网关归属校验，防跨租户误删；走写池）。
    pub async fn delete_by_id<E>(&self, id: Uuid) -> AppResult<bool>
    where
        E: TenantScoped,
        <E::PrimaryKey as PrimaryKeyTrait>::ValueType: From<Uuid>,
    {
        if self.find_by_id::<E>(id).await?.is_none() {
            return Ok(false); // 不存在或不属于本租户：按未命中处理
        }
        let res = E::delete_by_id(id)
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(res.rows_affected > 0)
    }
}
