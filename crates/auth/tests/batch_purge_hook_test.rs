//! A2 批删钩子契约测试（`delete_tenant` / `delete_account` 的 raw SQL 批量
//! `DELETE FROM sessions` 绕过 `SessionService::purge`，须显式接 native 派生行清理桥）。
//!
//! 断言钩子契约三条：
//! ① `before` 在批删事务**前**收到完整 `(tenant_id, session_id)` 清单；
//! ② `after` 在批删**提交后**才被调用（业务行确已删除）；
//! ③ `before` 返回 `Err` 时**整批中止**（业务侧一行未删、可安全重试）。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use auth::authz::{GrantsBook, TenantTeamService};
use db_core::SessionBatchPurgeListener;
use kv_core::memory::MemoryCache;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use util::AppError;
use uuid::Uuid;

fn or_panic<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> T {
    r.unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// 记录型批删钩子：可注入 `before` 失败，记录调用顺序与入参。
#[derive(Default)]
struct RecordingHook {
    before_calls: Arc<AtomicUsize>,
    after_calls: Arc<AtomicUsize>,
    fail_before: bool,
    /// `after` 被调用时业务会话行是否已删除（证明「提交后」语义）。
    sessions_gone_at_after: Arc<AtomicUsize>,
    seen: Arc<std::sync::Mutex<Vec<(Uuid, Uuid)>>>,
    db: Option<db_core::Database>,
}

#[async_trait::async_trait]
impl SessionBatchPurgeListener for RecordingHook {
    fn before_batch_purge<'a>(
        &'a self,
        sessions: &'a [(Uuid, Uuid)],
    ) -> db_core::BatchPurgeFuture<'a> {
        Box::pin(async move {
            self.before_calls.fetch_add(1, Ordering::SeqCst);
            self.seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(sessions);
            if self.fail_before {
                return Err(AppError::Database("mock before 失败".into()));
            }
            Ok(())
        })
    }

    fn after_batch_purge<'a>(
        &'a self,
        sessions: &'a [(Uuid, Uuid)],
    ) -> db_core::BatchPurgeFuture<'a> {
        let db = self.db.clone();
        Box::pin(async move {
            self.after_calls.fetch_add(1, Ordering::SeqCst);
            self.seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(sessions);
            // 业务行此刻必须已删除（「提交后」语义锚）
            if let Some(db) = db {
                let left = db_entities::sessions::Entity::find()
                    .filter(db_entities::sessions::Column::TenantId.eq(sessions[0].0))
                    .all(db.conn())
                    .await
                    .unwrap_or_default();
                if left.is_empty() {
                    self.sessions_gone_at_after.fetch_add(1, Ordering::SeqCst);
                }
            }
            Ok(())
        })
    }
}

struct Fixture {
    db: db_core::Database,
    svc: TenantTeamService,
    hook: Arc<RecordingHook>,
}

impl Fixture {
    async fn new(fail_before: bool) -> Self {
        let db = or_panic(
            db_core::Database::connect(&config::DatabaseSection {
                backend: "sqlite".into(),
                dsn: "sqlite::memory:".into(),
            })
            .await,
            "连接失败",
        );
        or_panic(db_migration::migrate(&db).await, "迁移失败");
        let book = Arc::new(GrantsBook::new(
            db.clone(),
            Arc::new(MemoryCache::<String, String>::new(1024)),
        ));
        let svc = TenantTeamService::new(db.clone(), book);
        let hook = Arc::new(RecordingHook {
            fail_before,
            db: Some(db.clone()),
            ..Default::default()
        });
        svc.set_session_batch_purge_listener(Some(hook.clone()));
        Self { db, svc, hook }
    }

    /// 造一个含两条 native 会话的租户（会话行带 project/provider 父行）。
    async fn tenant_with_sessions(&self) -> (Uuid, Vec<Uuid>) {
        let org = db_entities::fixtures::seed_org_new(self.db.conn(), true).await;
        let mut sessions = Vec::new();
        for _ in 0..2 {
            let project = db_entities::fixtures::seed_project(
                self.db.conn(),
                org.tenant,
                org.team,
                org.owner,
            )
            .await;
            let provider = db_entities::fixtures::seed_provider(
                self.db.conn(),
                org.tenant,
                org.team,
                org.owner,
            )
            .await;
            let sid = Uuid::now_v7();
            db_entities::sessions::ActiveModel {
                id: Set(sid),
                tenant_id: Set(org.tenant),
                owner_user_id: Set(org.owner),
                title: Set(Some("批删会话".into())),
                model_id: Set(None),
                settings: Set(None),
                source: Set(1),
                fork_session_id: Set(None),
                fork_ordinal: Set(None),
                last_active_at: Set(chrono::Utc::now()),
                created_at: Set(chrono::Utc::now()),
                updated_at: Set(chrono::Utc::now()),
                team_id: Set(org.team),
                visibility: Set(2),
                project_id: Set(project),
                provider_id: Set(provider),
            }
            .insert(self.db.conn())
            .await
            .unwrap_or_else(|e| panic!("建会话失败: {e}"));
            sessions.push(sid);
        }
        (org.tenant, sessions)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_purge_hook_runs_before_and_after_with_full_session_list() {
    let fx = Fixture::new(false).await;
    let (tenant, sessions) = fx.tenant_with_sessions().await;

    let affected = or_panic(fx.svc.delete_tenant(tenant).await, "delete_tenant 失败");
    let _ = affected;

    assert_eq!(
        fx.hook.before_calls.load(Ordering::SeqCst),
        1,
        "before 必须恰调用一次"
    );
    assert_eq!(
        fx.hook.after_calls.load(Ordering::SeqCst),
        1,
        "after 必须恰调用一次"
    );
    let seen = fx
        .hook
        .seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        seen.len(),
        4,
        "两次调用各带 2 条 (tenant, session)：{seen:?}"
    );
    for sid in &sessions {
        assert!(
            seen.iter().any(|(t, s)| *t == tenant && s == sid),
            "钩子必须收到每个将删会话：{sid} / {seen:?}"
        );
    }
    assert_eq!(
        fx.hook.sessions_gone_at_after.load(Ordering::SeqCst),
        1,
        "after 必须在业务行删除后才被调用"
    );

    // 会话确已删除（批删主体完成）
    let left = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"));
    assert!(left.is_empty(), "批删后会话必须清空");

    fx.db.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_purge_hook_error_aborts_the_whole_delete() {
    let fx = Fixture::new(true).await;
    let (tenant, sessions) = fx.tenant_with_sessions().await;

    let res = fx.svc.delete_tenant(tenant).await;
    assert!(res.is_err(), "before 失败必须上抛中止批删");

    // 业务侧一行未删（可安全重试）
    let left = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"));
    assert_eq!(left.len(), sessions.len(), "中止后会话必须原样保留");
    assert_eq!(
        fx.hook.after_calls.load(Ordering::SeqCst),
        0,
        "before 失败时绝不能调 after"
    );

    fx.db.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_purge_hook_absent_keeps_legacy_delete_behaviour() {
    // 未注入钩子（= native 内核关闭的默认形态）：批删行为与 main 完全一致。
    let fx = Fixture::new(false).await;
    fx.svc.set_session_batch_purge_listener(None);
    let (tenant, sessions) = fx.tenant_with_sessions().await;

    or_panic(fx.svc.delete_tenant(tenant).await, "delete_tenant 失败");
    assert_eq!(
        fx.hook.before_calls.load(Ordering::SeqCst),
        0,
        "未注入钩子时不得有回调"
    );
    assert_eq!(
        fx.hook.after_calls.load(Ordering::SeqCst),
        0,
        "未注入钩子时不得有回调"
    );
    let left = db_entities::sessions::Entity::find()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"));
    assert!(left.is_empty(), "批删本身照常完成");
    assert_eq!(sessions.len(), 2);

    fx.db.close().await;
}
