//! 集群装配冒烟（Task 11）：无外部依赖的失败路径 + env 门控的全栈路径。
//! 全栈路径需要 PG + Redis + S3（CI cluster 矩阵容器；D9：集群共享 DB 以 PG 先行），
//! 设 ADK_TEST_CLUSTER=1 才执行。仅 feature "cluster" 下编译（solo 整文件置空，
//! `cargo test --workspace` 默认面不引用 cluster_setup）。
//! goal P2 Task 6 追加：D9 双租约划界回归锁（SQLite 夹具，无外部容器依赖）。
#![cfg(feature = "cluster")]

use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{DurableRunStore, Enqueued, Llm, NewRun, RunFilter, RunState};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::SqliteRunStore;
use config::{GoalApprovalMode, GoalRunBudget, GoalSection};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn missing_node_id_cfg() -> config::AppConfig {
    // cluster 合法段组合（§5.5 交叉校验：cluster 必须 mysql/postgres + s3 + redis）——
    // serve_cluster 首步即 cfg.validate()?（与 serve_solo 同源），夹具必须给合法组合
    // 才能穿过校验到达目标失败步（ADK_NODE_ID 缺失）；postgres dsn 不会被消费
    // （校验与身份检查先于 db 连接，此测试路径连不上数据库即返回）。
    config::AppConfig {
        profile: config::Profile::Cluster,
        server: config::ServerSection {
            listen: "127.0.0.1:0".into(),
        },
        database: Some(config::DatabaseSection {
            backend: "postgres".into(),
            dsn: "postgres://adk:adk@127.0.0.1:1/adk".into(),
        }),
        storage: Some(config::StorageSection {
            backend: "s3".into(),
            endpoint: "http://127.0.0.1:1".into(),
            bucket: "adk-test".into(),
        }),
        kv: Some(config::KvSection {
            backend: "redis".into(),
            addrs: vec!["127.0.0.1:1".into()],
        }),
        cluster: Some(config::ClusterSection::default()),
        goal: None,
        telemetry: Default::default(),
        // scheduler/board/subagent 域（二期新增段）：默认关闭档——本夹具只穿 validate
        // 到达目标失败步，域段缺席语义与装配面无关（subagent enabled=false kill switch）
        scheduler: Default::default(),
        board: Default::default(),
        subagent: config::SubagentSection::default(),
        skill: config::SkillSection::default(),
        // web_fetch/browser/hooks/memory（后续批次新增段）：默认关闭档——同上，
        // 夹具只穿 validate（memory enabled=false 零泄漏缺省）
        web_fetch: Default::default(),
        browser: Default::default(),
        hooks: Default::default(),
        memory: config::MemorySection::default(),
        // [ha] 段（HA H1-b）：缺省保守值档（600/30/5/60/2000）——夹具只穿 validate
        ha: config::HaSection::default(),
    }
}

/// edition 2024 起 env 变更为 unsafe（进程级全局态）；两用例默认互斥执行
/// （reaches_ready 无 ADK_TEST_CLUSTER 时提前返回不动 env），set/remove 窗口
/// 竞态不影响断言。
#[allow(unsafe_code)] // edition 2024 起 env 变更为 unsafe；测试进程内串行假设成立
fn set_env(k: &str, v: &str) {
    // SAFETY：测试进程内串行假设成立（见上注），无其他线程并发读取同键
    unsafe { std::env::set_var(k, v) }
}

#[allow(unsafe_code)] // 同 set_env
fn remove_env(k: &str) {
    // SAFETY：同 set_env
    unsafe { std::env::remove_var(k) }
}

/// 裸 TCP GET（serve_test 同款惯例）：探活内部集群端点。零新 dev 依赖（登记
/// 偏差：brief 用 reqwest dev-dep，本实现以裸 TCP 替代——离线纪律 + 依赖面最小）。
async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .ok()
        .unwrap_or_else(|| panic!("连接失败"));
    let req = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// 裸 TCP POST JSON（同 http_get 惯例）：内部集群管理面写端点（bootstrap）。
async fn http_post_json(addr: std::net::SocketAddr, path: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .ok()
        .unwrap_or_else(|| panic!("连接失败"));
    let req = format!(
        "POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.ok();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// HTTP 响应 JSON 体截取（裸 TCP 读取含头；取首个 `{` 到末个 `}` 的片段——
/// 对 content-length 与 chunked 两种帧形态都稳健，chunk 大小行落在 `{` 之外）。
fn http_body_json(raw: &str) -> String {
    match (raw.find('{'), raw.rfind('}')) {
        (Some(s), Some(e)) if s < e => raw[s..=e].to_string(),
        _ => String::new(),
    }
}

/// ADK_TEST_DB_BACKEND 缺省时的 DSN scheme 推断（CI 接线最少面：只设
/// ADK_TEST_DB_DSN 即可）。
fn infer_backend_from_dsn(dsn: &str) -> String {
    if dsn.starts_with("postgres://") {
        "postgres".into()
    } else if dsn.starts_with("mysql://") {
        "mysql".into()
    } else {
        "sqlite".into()
    }
}

#[tokio::test]
async fn missing_node_id_is_clear_error() {
    // ADK_NODE_ID 未设置时必须给出明确指引（不 panic）
    remove_env("ADK_NODE_ID");
    let handle = server_core::cluster_setup::serve_cluster(
        missing_node_id_cfg(),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(handle.is_err());
    let msg = handle.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        msg.contains("ADK_NODE_ID"),
        "错误信息必须指明缺失的环境变量：{msg}"
    );
}

/// 负例（§5.5 回归）：cluster profile 配 sqlite backend 必须在装配入口被 validate
/// 拒绝——不允许 cluster 节点以 sqlite backend 静默启动后运行期才在共享协调面上
/// 暴露不一致。validate 是 serve_cluster 首步纯同步检查，无外部依赖（离线可跑）。
#[tokio::test]
async fn cluster_sqlite_backend_rejected_at_entry() {
    let mut cfg = missing_node_id_cfg();
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: ":memory:".into(),
    });
    let handle =
        server_core::cluster_setup::serve_cluster(cfg, tokio_util::sync::CancellationToken::new())
            .await;
    assert!(
        handle.is_err(),
        "cluster + sqlite backend 必须被入口校验拒绝"
    );
    let msg = handle.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        msg.contains("mysql/postgres"),
        "错误信息必须指明 cluster 数据库后端约束（mysql/postgres）：{msg}"
    );
}

#[tokio::test]
async fn cluster_stack_reaches_ready() {
    if std::env::var("ADK_TEST_CLUSTER")
        .ok()
        .filter(|v| v == "1")
        .is_none()
    {
        return; // 需要真实 PG + Redis（CI cluster 矩阵设置 ADK_TEST_CLUSTER=1 与配套连接串；D9 PG 先行）
    }
    set_env("ADK_NODE_ID", "1");
    let mut cfg = missing_node_id_cfg();
    if let Ok(dsn) = std::env::var("ADK_TEST_DB_DSN") {
        // backend 缺省从 DSN scheme 推断（CI 只需 ADK_TEST_DB_DSN 一个变量；
        // ADK_TEST_DB_BACKEND 显式覆盖保留）——空 backend 会让 validate 以难排查
        // 的形态拒绝
        let backend = std::env::var("ADK_TEST_DB_BACKEND")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| infer_backend_from_dsn(&dsn));
        cfg.database = Some(config::DatabaseSection { backend, dsn });
    }
    if let Ok(addr) = std::env::var("ADK_TEST_REDIS") {
        let stripped = addr
            .strip_prefix("redis://")
            .unwrap_or_default()
            .to_string();
        if let Some(kv) = &mut cfg.kv {
            kv.addrs = vec![stripped];
        }
    }
    let shutdown = tokio_util::sync::CancellationToken::new();
    let handle = server_core::cluster_setup::serve_cluster(cfg, shutdown.clone()).await;
    let Some(h) = handle.ok() else {
        remove_env("ADK_NODE_ID");
        panic!("全栈装配必须到达 ready");
    };
    // 探活：内部集群状态端点可达
    let url_path = "/internal/cluster/status";
    let (status, body) = http_get(h.addr, url_path).await;
    assert_eq!(status, 200, "status 端点必须可达（内部集群管理面）：{body}");
    // B1 组建链路真验：经 /internal/cluster/bootstrap 提交单成员组建 → status 见
    // is_leader=true 且 meta.members 非空（原用例只探活 status——无 bootstrap 也
    // ready 的假绿面，正是审查报告指出的 cluster_setup_test 缺口）。
    let bootstrap_addr = format!("http://{}", h.addr);
    let bootstrap_body = format!(r#"{{"nodes":[{{"node_id":1,"addr":"{bootstrap_addr}"}}]}}"#);
    let (bstatus, bbody) =
        http_post_json(h.addr, "/internal/cluster/bootstrap", &bootstrap_body).await;
    assert_eq!(
        bstatus, 200,
        "bootstrap 端点必须组建成功（单成员起步合法）：{bbody}"
    );
    let (sstatus, sbody) = http_get(h.addr, url_path).await;
    assert_eq!(sstatus, 200, "组建后 status 必须仍可达：{sbody}");
    let sj: serde_json::Value = serde_json::from_str(&http_body_json(&sbody))
        .unwrap_or_else(|e| panic!("status 响应不是合法 JSON：{e}"));
    assert_eq!(
        sj.get("is_leader").and_then(|v| v.as_bool()),
        Some(true),
        "组建后本节点必须当选 Leader（J1 判定锚）：{sj}"
    );
    let meta_members = sj
        .pointer("/meta/members")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    assert_eq!(
        meta_members, 1,
        "组建后 ClusterMeta 成员表必须含 1 个成员（权威快照就绪）：{sj}"
    );
    h.shutdown.cancel(); // main 现状 ServerHandle 字段：shutdown 为 CancellationToken
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server_core::join(h.addr),
    )
    .await;
    assert!(
        stopped.map(|r| r.is_ok()).unwrap_or(false),
        "优雅关停必须在超时内完成"
    );
    remove_env("ADK_NODE_ID");
}

// ---------------------------------------------------------------------------
// 用例（goal P2 Task 6）：D9 双租约划界回归锁——goal 无人值守轮不占会话租约。
//
// cluster 装配形态的最小同构面（serve_cluster 第 5/8 步）：lease store 与 goal
// 装配并存、共用同一业务库实例。断言两层语义：
// ① goal worker claim 执行轮全程不 acquire 会话租约（leases 表 session:{id} 键
//    只服务 attended run——agent::service 收尾显式 release；cluster 面经
//    NodeScopedSessionLease 装饰器进 AgentDeps；goal 轮的执行权由 adk_runs lease
//    管——claim 单赢家 + epoch fencing，与 leases/session_assignments 无关，
//    goals 表不带任何租约列）；
// ② 同会话 attended run 持约中，无人值守轮照常认领执行（不同租约域互不阻塞；
//    concurrency_key 串行只约束 run 层不并发双跑），且 goal 侧不触碰他人租约。
// SQLite 夹具，无外部容器依赖（-p 单跑纪律：`cargo test -p server-core
// --features cluster --test cluster_setup_test`）。
// ---------------------------------------------------------------------------
#[tokio::test]
async fn goal_unattended_run_does_not_acquire_session_lease() {
    const D9_QUEUE: &str = "goal-d9-q";
    // 业务库（goals/sessions/tenants/users 全表迁移 + 父行造数；lease 行同库）
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("夹具失败：{e:?}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("业务库迁移失败：{e:?}"));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let team = Uuid::now_v7();
    for (sql, values) in [
        (
            "INSERT INTO tenants (id, name, created_at) VALUES (?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-d9".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO users (id, username, password_hash, display_name, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("goal-d9-tester".into())),
                sea_orm::Value::String(Some("hash".into())),
                sea_orm::Value::String(Some("goal 双租约划界测试用户".into())),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        // 会话 create 内部链（批4a-v2 供应商绑定必选语义 + 组织基座团队归属）：
        // fallback_team 需未归档 teams 行、first_team_provider 兜底需团队启用
        // 供应商行——缺任一 ensure_session 即 上游服务错误（历史腐化补种）
        (
            "INSERT INTO teams (id, tenant_id, name, created_by, created_at, archived_at) \
             VALUES (?, ?, ?, ?, ?, NULL)",
            vec![
                sea_orm::Value::Uuid(Some(team)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-d9 默认团队".into())),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some("2026-12-06T00:00:00Z".into())),
            ],
        ),
        (
            "INSERT INTO llm_providers (id, tenant_id, name, protocol, base_url, api_key_enc, \
             key_suffix, enabled, team_id, visibility, owner_user_id) \
             VALUES (?, ?, ?, ?, ?, NULL, NULL, 1, ?, 1, ?)",
            vec![
                sea_orm::Value::Uuid(Some(Uuid::now_v7())),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::String(Some("goal-d9-provider".into())),
                sea_orm::Value::SmallInt(Some(1)),
                sea_orm::Value::String(Some("http://127.0.0.1:1".into())),
                sea_orm::Value::Uuid(Some(team)),
                sea_orm::Value::Uuid(Some(owner)),
            ],
        ),
    ] {
        use sea_orm::ConnectionTrait;
        if db
            .conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                sql,
                values,
            ))
            .await
            .is_err()
        {
            panic!("租户/属主父行造数失败");
        }
    }
    // P4：观察仪器直用底层框架 LeaseStore（`session:{id}` 键上已无任何生产写入方，
    // 本测试仍以该键为断言锚——goal 轮全程不得触碰它）
    let lease_store: Arc<dyn adk_core::LeaseStore> = Arc::new(adk_core::InMemoryLeaseStore::new());
    let session = Uuid::now_v7();
    let lease_key = format!("session:{session}");
    // current 活性自检（防恒 None 假通过）：acquire → held → release → 空
    let guard = lease_store
        .acquire(
            &lease_key,
            &Uuid::now_v7().to_string(),
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("自检 acquire 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("空库自检 acquire 必须成功持有"));
    assert!(
        lease_store
            .current(&lease_key)
            .await
            .unwrap_or_else(|e| panic!("自检 current 失败：{} {}", e.code, e.message))
            .is_some(),
        "自检：acquire 后 current 必须在册"
    );
    lease_store
        .release(&guard)
        .await
        .unwrap_or_else(|e| panic!("自检 release 失败：{} {}", e.code, e.message));
    assert!(
        lease_store
            .current(&lease_key)
            .await
            .unwrap_or_else(|e| panic!("自检 current 失败：{} {}", e.code, e.message))
            .is_none(),
        "自检：release 后 current 必须为空"
    );

    // goal 装配（ScriptedLlm 两轮各 usage=5、token_budget=10——两轮记账触顶
    // budget_limited 停链，goal_assembly_test 用例 3 同款节奏）
    let root = std::env::temp_dir().join(format!("goal-d9-obj-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).ok();
    let objects = storage::ObjectStorage::new(&config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    })
    .unwrap_or_else(|e| panic!("对象存储构造失败：{e}"));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), objects),
    ));
    let file = std::env::temp_dir().join(format!("goal-d9-runs-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        file.to_string_lossy().replace('\\', "/")
    );
    let store = SqliteRunStore::new(&url)
        .await
        .unwrap_or_else(|e| panic!("SqliteRunStore 连接失败：{} {}", e.code, e.message));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("adk_runs 迁移失败：{} {}", e.code, e.message));
    let runs: Arc<dyn DurableRunStore> = Arc::new(store);
    let llm = Arc::new(ScriptedLlm::new(
        "goal-d9-llm",
        [
            // goal 两轮（各 usage=5，记账触顶 budget_limited 停链）
            ScriptedResponse::text("划界首轮回答").with_usage(adk_core::UsageMetadata {
                total_token_count: 5,
                ..adk_core::UsageMetadata::default()
            }),
            ScriptedResponse::text("划界续跑回答").with_usage(adk_core::UsageMetadata {
                total_token_count: 5,
                ..adk_core::UsageMetadata::default()
            }),
            // 并存段 board 形态 run 消费（同会话同 worker 同模型——脚本余量防
            // 恢复判定重试多耗；首轮成功即 Completed）
            ScriptedResponse::text("drain done 1"),
            ScriptedResponse::text("drain done 2"),
            ScriptedResponse::text("drain done 3"),
        ],
    ));
    let factory: Arc<dyn Fn() -> util::AppResult<Runner> + Send + Sync> = {
        let runs = runs.clone();
        let sessions = sessions.clone();
        let llm = llm.clone();
        let app_name = tenant.to_string();
        Arc::new(move || {
            let agent = LlmAgentBuilder::new("goal_d9_agent")
                .instruction("按脚本回答。")
                .model(llm.clone() as Arc<dyn Llm>)
                .build()
                .map_err(|e| util::AppError::Internal(format!("LlmAgent 构建失败：{e}")))?;
            Runner::builder()
                .app_name(app_name.clone())
                .agent(Arc::new(agent))
                .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
                .durable_run_store(runs.clone())
                .build()
                .map_err(|e| {
                    util::AppError::Internal(format!("Runner 构建失败：{} {}", e.code, e.message))
                })
        })
    };
    let section = GoalSection {
        enabled: true,
        queue: D9_QUEUE.into(),
        workers: 1,
        lease_ttl_secs: 5,
        poll_interval_ms: 50,
        heartbeat_interval_secs: 1,
        max_attempts: 3,
        approval_mode: GoalApprovalMode::Pause,
        wait_expires_secs: 3600,
        run_budget: GoalRunBudget::default(),
        empty_run_blocked_threshold: 3,
        verify_every_rounds: 5,
    };
    let cfg = config::AppConfig {
        goal: Some(section),
        ..config::AppConfig::default()
    };
    let bus = bus::EventBus::new(Arc::new(kv_memory::MemoryPubSub::new(64)));
    let input = server_core::GoalAssemblyInput {
        cfg: &cfg,
        db: Arc::new(db.clone()),
        storage: storage::ObjectStorage::new(&config::StorageSection::default())
            .unwrap_or_else(|e| panic!("测试存储构造失败：{e}")),
        bus,
        runs: runs.clone(),
        // 组织基座 Task 3.3 更名（runner_factory → runner_provider）：固定工厂
        // 经 FactoryRunnerProvider 包一层（忽略 run 身份，测试同建同构）；
        // Arc<dyn Fn> 不实现 Fn 本体——新闭包捕获 Arc 后经 deref 调用
        runner_provider: Arc::new(goal::FactoryRunnerProvider(move || factory())),
        subagent: None,
        artifacts: None,        // 产物抄送桥（F3）——测试形态旁路
        audit: None,            // 治理审计挂点（对账裁定项二）——测试形态旁路
        approval_service: None, // 审批服务注入（对账裁定项二）——测试形态旁路
    };
    let shutdown = CancellationToken::new();
    let assembly = server_core::assemble_goal(input, shutdown.clone())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("enabled 装配必须产出 GoalAssembly"));

    // ① goal 轮排空：start_goal → 两轮记账触顶 budget_limited 停链
    let snap = assembly
        .lifecycle
        .start_goal(tenant, &owner.to_string(), session, "划界目标", Some(10))
        .await
        .unwrap_or_else(|e| panic!("start_goal 失败：{e}"));
    let goal_uid = Uuid::parse_str(&snap.goal_id).unwrap_or_default();
    let drained = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let st = assembly
                .store
                .get(goal_uid)
                .await
                .ok()
                .flatten()
                .map(|g| g.status)
                .unwrap_or_default();
            if st != "active" {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    match drained {
        Ok(st) if st == "budget_limited" => {}
        other => panic!("15s 内应排空至 budget_limited 停链，实际 {other:?}"),
    }
    // run 正常完成（排空证据）：无运行态残留（收尾态不锁具体变体——两轮预算
    // 收尾 Completed / Failed{retryable} requeue 均合规）
    let all = runs
        .list(RunFilter::default().queue(D9_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
    for record in &all {
        if matches!(
            record.state,
            RunState::Queued | RunState::Running | RunState::Waiting
        ) {
            panic!(
                "排空后不得有运行态残留：{} {:?}",
                record.run_id, record.state
            );
        }
    }
    // D9 划界断言：goal 全程未占会话租约
    assert!(
        lease_store
            .current(&lease_key)
            .await
            .unwrap_or_else(|e| panic!("current 失败：{} {}", e.code, e.message))
            .is_none(),
        "无人值守轮不得占会话租约（会话租约全程无主）"
    );

    // ② 并存段：同会话「attended 持约」模拟（P4 起真实 attended 执行不再 acquire
    // 会话租约——本段保留为「外来持约者与 goal 轮并存互不干扰」的划界锁），
    // 无人值守轮照常认领执行，且不触碰他人租约
    let attended_guard = lease_store
        .acquire(
            &lease_key,
            &Uuid::now_v7().to_string(),
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("模拟 attended acquire 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("模拟 attended 持约必须成功"));
    let run = NewRun::new(
        D9_QUEUE,
        tenant.to_string(),
        owner.to_string(),
        "goal",
        json!({ "source": "board", "text": "drain", "chain_depth": 1 }),
    )
    .with_session_id(session.to_string());
    let board_run_id = match runs.enqueue(run).await {
        Ok(Enqueued::Created(record)) | Ok(Enqueued::Existing(record)) => record.run_id,
        other => panic!("enqueue 应 Created/Existing，实际 {other:?}"),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let states = runs
            .list(RunFilter::default().queue(D9_QUEUE))
            .await
            .unwrap_or_else(|e| panic!("runs.list 失败：{} {}", e.code, e.message));
        let board_state = states
            .iter()
            .find(|r| r.run_id == board_run_id)
            .map(|r| r.state);
        if board_state == Some(RunState::Completed) {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("15s 内持约并存的无人值守轮未完成，实际 {board_state:?}（全部 {states:?}）");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        lease_store
            .current(&lease_key)
            .await
            .unwrap_or_else(|e| panic!("current 失败：{} {}", e.code, e.message))
            .is_some(),
        "无人值守轮执行不得触碰外来持有的会话租约"
    );
    lease_store
        .release(&attended_guard)
        .await
        .unwrap_or_else(|e| panic!("attended guard 释放失败：{} {}", e.code, e.message));

    // 关停协作：cancel 后 worker 任务在限期内退出
    shutdown.cancel();
    for handle in assembly.workers {
        let exited = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        assert!(exited, "worker 任务必须随 shutdown 限时退出");
    }
}
