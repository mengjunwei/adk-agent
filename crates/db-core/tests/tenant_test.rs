//! TenantScope 网关行为测试（设计 §2.1 规范 4）。软删机制已退役（2026-12-20
//! 硬删裁定）——网关只剩 tenant 注入与跨租户防探测语义。
mod common;

use common::demo;
use sea_orm::ActiveModelTrait;
use sea_orm::EntityTrait;
use uuid::Uuid;

fn row(tenant: Uuid, name: &str) -> demo::ActiveModel {
    demo::ActiveModel {
        id: sea_orm::ActiveValue::Set(Uuid::now_v7()),
        tenant_id: sea_orm::ActiveValue::Set(tenant),
        name: sea_orm::ActiveValue::Set(name.into()),
    }
}

#[tokio::test]
async fn find_injects_tenant_scope() {
    let Ok(db) = common::setup().await else {
        panic!("夹具失败")
    };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let scope1 = db.tenant_scope(t1);
    row(t1, "a").insert(db.conn()).await.ok();
    row(t1, "b").insert(db.conn()).await.ok();
    row(t2, "c").insert(db.conn()).await.ok(); // 他租户
    let names: Vec<String> = scope1
        .find::<demo::Entity>()
        .all(db.read_conn())
        .await
        .ok()
        .map(|rows| rows.into_iter().map(|m| m.name).collect())
        .unwrap_or_default();
    assert_eq!(
        names,
        vec!["a".to_string(), "b".to_string()],
        "tenant 注入必须生效：只见本租户行"
    );
    let scope2 = db.tenant_scope(t2);
    let cnt = scope2
        .find::<demo::Entity>()
        .all(db.read_conn())
        .await
        .map(|r| r.len())
        .unwrap_or(0);
    assert_eq!(cnt, 1, "租户隔离：只见本租户数据");
}

#[tokio::test]
async fn find_by_id_enforces_tenant_boundary() {
    let Ok(db) = common::setup().await else {
        panic!("夹具失败")
    };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let m = row(t1, "a").insert(db.conn()).await.ok();
    let Some(m) = m else { panic!("插入失败") };
    // 正确租户可见
    let hit = db
        .tenant_scope(t1)
        .find_by_id::<demo::Entity>(m.id)
        .await
        .ok()
        .flatten();
    assert!(hit.is_some());
    // 他租户查同 id：防探测合并为不存在（None）
    let miss = db
        .tenant_scope(t2)
        .find_by_id::<demo::Entity>(m.id)
        .await
        .ok()
        .flatten();
    assert!(miss.is_none(), "跨租户主键点查必须返回 None");
}

#[tokio::test]
async fn delete_by_id_rejects_cross_tenant() {
    let Ok(db) = common::setup().await else {
        panic!("夹具失败")
    };
    let t1 = Uuid::now_v7();
    let t2 = Uuid::now_v7();
    let m = row(t1, "a").insert(db.conn()).await.ok();
    let Some(m) = m else { panic!("插入失败") };
    // 他租户删：未命中（false）且数据仍在
    let del = db
        .tenant_scope(t2)
        .delete_by_id::<demo::Entity>(m.id)
        .await
        .unwrap_or(false);
    assert!(!del);
    let total = demo::Entity::find()
        .all(db.conn())
        .await
        .map(|r| r.len())
        .unwrap_or(0);
    assert_eq!(total, 1);
    // 本租户删：命中（硬删语义——行级消失）
    let del = db
        .tenant_scope(t1)
        .delete_by_id::<demo::Entity>(m.id)
        .await
        .unwrap_or(false);
    assert!(del);
    let total = demo::Entity::find()
        .all(db.conn())
        .await
        .map(|r| r.len())
        .unwrap_or(0);
    assert_eq!(total, 0, "删除后行级消失（硬删语义）");
}
