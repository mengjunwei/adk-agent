//! SessionRouter 测试基建：SQLite 内存库（经 db-migration 恒建全表）+ 可编程成员视图。
//! 事件断言直查 session_events 表（接管补写经真 TranscriptStore 落库）。
use std::collections::HashMap;
use std::sync::Arc;

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use cluster::NodeView;

/// 可编程视图：节点集合与负载可变（tokio::sync::Mutex）。
/// 节点以 (addr, uuid, load) 三元组描述——uuid 即协调库行映射键（头部身份映射）。
pub struct FakeView {
    pub nodes: tokio::sync::Mutex<Vec<NodeView>>,
}

#[async_trait::async_trait]
impl cluster::MembershipView for FakeView {
    async fn live_nodes(&self) -> Vec<NodeView> {
        self.nodes.lock().await.clone()
    }
}

impl FakeView {
    pub fn with(nodes: Vec<(String, String, u64)>) -> Self {
        Self {
            nodes: tokio::sync::Mutex::new(
                nodes
                    .into_iter()
                    .map(|(addr, uuid, sessions)| NodeView {
                        node_id: addr.clone(),
                        uuid,
                        addr,
                        state: "Alive".into(),
                        heartbeat: 1,
                        load: HashMap::from([("sessions".to_string(), sessions.to_string())]),
                    })
                    .collect(),
            ),
        }
    }
}

/// 可控时钟（框架 LeaseStore 过期判定注入——"时间快进"制造 guard 过期的测试面）。
#[derive(Debug)]
pub struct TestClock(std::sync::Mutex<chrono::DateTime<chrono::Utc>>);

impl TestClock {
    pub fn start() -> Arc<Self> {
        Arc::new(Self(std::sync::Mutex::new(chrono::Utc::now())))
    }

    /// 时间快进（秒）：仅影响框架租约的过期判定；assignment 行的新鲜度判定走
    /// 路由内部 chrono::now（表操作 expire_assignment 独立注入），两时间轴不交叠。
    pub fn advance_seconds(&self, secs: i64) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) += chrono::Duration::seconds(secs);
    }
}

impl adk_core::Clock for TestClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 租约夹具（进程内 InMemory + 可控时钟 + 单桥接实例，评审 I-2 后与生产装配同构）：
/// 返回 (桥接实例, 装箱底层 store, 时钟)——SessionRouter 与"run 侧 acquire"共用同一
/// 桥接实例（门闩互斥，语义对齐跨节点共享协调库）；current/epoch 断言走底层 store
/// 直读（桥接不暴露观测面）。
pub fn lease_fixture() -> (
    agent::StoreSessionLease,
    Arc<dyn adk_core::LeaseStore>,
    Arc<TestClock>,
) {
    let clock = TestClock::start();
    let store: Arc<dyn adk_core::LeaseStore> =
        Arc::new(adk_core::InMemoryLeaseStore::new().with_clock(clock.clone()));
    (
        agent::StoreSessionLease::new(Arc::clone(&store)),
        store,
        clock,
    )
}

/// 故障注入：推进时钟使 guard 过 TTL（接管 acquire 仲裁测试的时间快进，模拟
/// "宕机节点 guard 已过 TTL"）。guard TTL 30s，快进 120s 保守覆盖。
pub fn expire_guard(clock: &Arc<TestClock>) {
    clock.advance_seconds(120);
}

/// 建测试库（临时文件 SQLite，读写双池）+ 迁移建全表。
/// migrate 失败 panic 化（P3-5）：schema 漂移/迁移损坏必须显式失败，不得经 `?`
/// 静默跳过造成"环境不可用"假绿通道（test_sqlite 失败仍按环境不可用跳过惯例）。
pub async fn setup_db() -> Option<Arc<db_core::Database>> {
    let db = db_core::Database::test_sqlite().await.ok()?;
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("测试库迁移失败（schema 漂移即显式失败）: {e}"));
    Some(Arc::new(db))
}

/// 真 TranscriptStore（takeover 补写断言经它落库后查表验证）。
pub async fn transcript_for(db: &Arc<db_core::Database>) -> Option<transcript::TranscriptStore> {
    let root =
        std::env::temp_dir().join(format!("adk-router-tr-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok()?;
    let storage = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .ok()?;
    Some(transcript::TranscriptStore::new(
        db.as_ref().clone(),
        storage,
    ))
}

/// 种子会话行（TranscriptStore::append 的前提）。
/// 对齐：sessions.owner_user_id/source/三个时间戳列 NOT NULL 且无 DB 默认，
/// owner_user_id 经 FK 引用 users（foreign_keys=ON）——先种 users 父行再种 sessions
/// （audit_test.rs 同款字段全集），插入失败显式 panic（消除夹具静默假绿）。
pub async fn seed_session(db: &Arc<db_core::Database>, session_id: uuid::Uuid) {
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    // 会话自组织基座迁移起归属团队（team_id NOT NULL FK→teams，teams FK→tenants）——
    // 先补 tenants / teams 父行再种 sessions。
    db_entities::tenants::ActiveModel {
        id: Set(tenant),
        status: Set(1),
        archived_at: Set(None),
        name: Set(format!("router-it-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),
        created_by: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 tenants 失败: {e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some("router-it".into())),
        deleted_username: Set(None),
        password_hash: Set("x".into()),
        display_name: Set("router-it".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 users 失败: {e}"));
    // teams.created_by FK→users——用户行先行
    let team = uuid::Uuid::now_v7();
    db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("默认团队".into()),
        created_by: Set(owner),
        created_at: Set(chrono::Utc::now()),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 teams 失败: {e}"));
    // 默认项目行（必选语义 FK 父行）
    let now = chrono::Utc::now();
    db_entities::projects::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("默认项目".into()),
        description: Set(None),
        created_by: Set(owner),
        archived_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 projects 失败: {e}"));
    let project_id = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team))
        .filter(db_entities::projects::Column::Name.eq("默认项目"))
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具查询 projects 失败: {e}"))
        .unwrap_or_else(|| panic!("默认项目行应存在"))
        .id;
    let now = chrono::Utc::now();
    // 供应商行（sessions.provider_id 必选语义 FK 父行）
    let provider = uuid::Uuid::now_v7();
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("router-it-provider".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 providers 失败: {e}"));
    db_entities::sessions::ActiveModel {
        id: Set(session_id),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project_id),
        provider_id: Set(provider),
        title: Set(None),
        model_id: Set(None),
        settings: Set(None),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("夹具插入 sessions 失败: {e}"));
}

/// 直插尾部事件序列（模拟既有会话历史；kind 用 transcript::EventKind 常量）。
/// tenant_id 非空列（设计 §2.2）：夹具内生成独立租户（路由判定不读 tenant）。
/// 对齐：session_events.created_at NOT NULL 无 DB 默认，须显式 Set。
pub async fn insert_tail_events(
    db: &Arc<db_core::Database>,
    session_id: uuid::Uuid,
    kinds: &[i16],
) {
    let tenant = uuid::Uuid::now_v7();
    let now = chrono::Utc::now();
    for (i, kind) in kinds.iter().enumerate() {
        db_entities::session_events::ActiveModel {
            session_id: Set(session_id),
            tenant_id: Set(tenant),
            ordinal: Set(i as i64 + 1),
            kind: Set(*kind),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具插入 session_events 失败: {e}"));
    }
}

/// 读 assignment 行（generation / lease_expires_at / node_id 断言用）。
pub async fn assignment_row(
    db: &Arc<db_core::Database>,
    session_id: uuid::Uuid,
) -> Option<db_entities::session_assignments::Model> {
    db_entities::session_assignments::Entity::find()
        .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
        .one(db.conn())
        .await
        .unwrap_or_default()
}

/// 故障注入：把 assignment 行的 lease_expires_at 置为过去（心跳/接管测试的时间快进，
/// 模拟"持有节点心跳停摆"）。行必须已存在（先 assign）。
pub async fn expire_assignment(db: &Arc<db_core::Database>, session_id: uuid::Uuid) {
    let res = db_entities::session_assignments::Entity::update_many()
        .col_expr(
            db_entities::session_assignments::Column::LeaseExpiresAt,
            Expr::val(chrono::Utc::now() - chrono::Duration::seconds(60)),
        )
        .filter(db_entities::session_assignments::Column::SessionId.eq(session_id))
        .exec(db.conn())
        .await
        .unwrap_or_else(|e| panic!("夹具过期 assignment 失败: {e}"));
    if res.rows_affected != 1 {
        panic!("夹具过期 assignment 未命中行（应先 assign 建行）");
    }
}

/// 统计指定 kind 的落库事件数（run_interrupted 断言）。
pub async fn count_events(db: &Arc<db_core::Database>, session_id: uuid::Uuid, kind: i16) -> usize {
    db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .filter(db_entities::session_events::Column::Kind.eq(kind))
        .all(db.conn())
        .await
        .unwrap_or_default()
        .len()
}

/// 尾部事件倒序读（调试辅助；SessionRouter 生产判定同款查询形态）。
#[allow(dead_code)]
pub async fn tail_kinds(
    db: &Arc<db_core::Database>,
    session_id: uuid::Uuid,
    limit: u64,
) -> Vec<i16> {
    db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .order_by_desc(db_entities::session_events::Column::Ordinal)
        .limit(limit)
        .all(db.conn())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.kind)
        .collect()
}
