//! server-core：DI 装配 + profile + 生命周期（§5.1 启动顺序 / §5.2 优雅关停六步）。
//! 能力域 feature 在此汇聚（agent/auth 恒开；mcp/attachments/audit/approval/sandbox
//! 可关、oidc/cluster 可选），域服务经 http-api 的 AppState 注入——主装配零 cfg 散布
//! （§1.3）。
use sea_orm::EntityTrait;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;
use util::AppResult;

pub struct ServerHandle {
    pub addr: std::net::SocketAddr,
    pub shutdown: CancellationToken,
}

/// serve 后台任务注册表（守住 ServerHandle{addr,shutdown} 两字段契约的唯一途径；
/// 单进程一键一 serve，桌面/服务器形态各自独立进程）。
static TASKS: OnceLock<
    std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>>,
> = OnceLock::new();

fn tasks() -> &'static std::sync::Mutex<HashMap<std::net::SocketAddr, tokio::task::JoinHandle<()>>>
{
    TASKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// 等待某 addr 的服务任务退出（优雅关停完成后返回）；无该 addr 的任务（未 serve /
/// 已 join 过）立即返回。
pub async fn join(addr: std::net::SocketAddr) -> AppResult<()> {
    let handle = tasks().lock().ok().and_then(|mut m| m.remove(&addr));
    if let Some(h) = handle {
        h.await
            .map_err(|e| util::AppError::Internal(format!("服务任务 join 失败：{e}")))?;
    }
    Ok(())
}

/// 装配并启动服务（§5.1：config → telemetry → db(迁移) → kv → storage → lease → 域
/// 服务 → http）。返回 handle 后立即生效；shutdown 触发 §5.2 优雅关停。
pub async fn serve(cfg: config::AppConfig, shutdown: CancellationToken) -> AppResult<ServerHandle> {
    // ① config 校验（profile × 段交叉 + 编译期 feature 校验，§5.5）
    cfg.validate()?;
    check_compiled_features(&cfg)?;
    // ② telemetry（重复初始化安全忽略——同进程测试多次 serve）
    let tele_cfg = telemetry::TelemetryConfig {
        otlp_endpoint: cfg.telemetry.otlp_endpoint.clone(),
        log_level: cfg.telemetry.log_level.clone(),
    };
    drop(telemetry::init(&tele_cfg));
    // ③ db + 迁移（恒建全表，§1.3 连带行为矩阵）
    let db_section = cfg
        .database
        .clone()
        .ok_or_else(|| util::AppError::Invalid("配置缺 [database] 段".into()))?;
    let db = db_core::Database::connect(&db_section).await?;
    db_migration::migrate(&db).await?;
    // ④ kv（solo=memory；cluster=redis——fail-open 降级语义在 kv 层，§5.6）
    let (cache, pubsub): (
        Arc<dyn kv_core::Cache<String, String>>,
        Arc<dyn kv_core::PubSub>,
    ) = if cfg.kv.as_ref().map(|k| k.backend.as_str()) == Some("redis") {
        // kv-redis crate 由计划 2 承接、计划 4 未产出（登记 deviations）：配置 redis
        // 时明确报错而非静默降级内存 kv（fail-closed，防部署者误以为已持久化）
        return Err(util::AppError::Invalid(
            "配置 kv.backend=redis 但本构建未编译 redis 能力（kv-redis 由第 6 份计划接线）".into(),
        ));
    } else {
        let mem = Arc::new(kv_memory_shim::MemoryKv::new());
        let cache: Arc<dyn kv_core::Cache<String, String>> = mem.clone();
        let pubsub: Arc<dyn kv_core::PubSub> = mem;
        (cache, pubsub)
    };
    // ⑤ storage（solo=LocalFileSystem fsync=true；cluster=S3）
    let storage_section = cfg.storage.clone().unwrap_or_default();
    let storage = storage::ObjectStorage::new(&storage_section)?;
    // ⑥ lease（全系统互斥唯一出口；solo 落同一 SQLite 同样成立）
    let lease_store = Arc::new(lease::LeaseStore::new(db.clone()));
    // ⑦ 域服务装配（agent/auth 恒开链）
    let key: Arc<dyn util_crypto::KeyProvider> = Arc::new(util_crypto::EnvKeyProvider);
    let bus = bus::EventBus::new(pubsub);
    let default_tenant = db_entities::tenants::Entity::find()
        .one(db.conn())
        .await
        .ok()
        .flatten()
        .map(|t| t.id)
        .unwrap_or_else(uuid::Uuid::new_v4);
    let auth = Arc::new(authn::AuthService::new(
        db.clone(),
        util_crypto::jwt::JwtIssuer::new(&key.master_key()?),
    ));
    let authz = Arc::new(authz::GrantsBook::new(db.clone(), cache.clone()));
    // TranscriptStore 不可 Clone（测试夹具同款惯例：各消费方独立构造，local 后端同
    // 根目录语义等价）
    let sessions = Arc::new(session::SessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), storage.clone()),
    ));
    // 审批门（Task 9）：恒构造（等待表被 http-api approve/ask-answer 端点依赖）；
    // `approval` feature 仅控能力清单标记（设计 §1.3 审批域不可裁出编译面）
    let approval_gate = Arc::new(approval::ApprovalGateImpl::new(db.clone(), default_tenant));
    // 沙箱调度 gate（ledger ⑥：第三层管线的白名单直判桥——复合命令先验 + 白名单 +
    // 后端真沙箱三重判定在 SandboxExecutor::allows_direct；Windows 占位后端不直放）
    #[cfg(feature = "sandbox")]
    approval::set_sandbox_gate(Arc::new(SandboxGateBridge::new()))
        .map_err(|e| util::AppError::Internal(e.to_string()))?;

    // LLM 三级解析装配（契约 E，ledger ⑨）：DB 三级解析 → 解析器（provider 构造
    // ProviderFactory 内聚在 agent run 装配段消费）
    let model_source: Arc<dyn llm::ModelSource> =
        Arc::new(llm::DbModelSource::new(db.clone(), key.clone()));
    let resolver = Arc::new(llm::ModelResolver::new(model_source));
    // 工具聚合（ledger ⑨）：builtin 注册表（shell 执行经沙箱桥）+ mcp toolsets，
    // 外层包审批过滤视图（只有 shell 类工具走三层裁决，ledger ①）
    let mut members: Vec<Arc<dyn adk_core::Toolset>> = Vec::new();
    members.push(Arc::new(ApprovalFilterToolset {
        name: "builtin",
        inner: Arc::new(build_builtin_toolset(
            storage.clone(),
            approval_gate.clone(),
        )),
        gate: approval_gate.clone(),
    }));
    // MCP 运行时挂载（mcp feature）：enabled 行 → 内核 build_toolset（命名
    // mcp__{slug}__{tool}）→ 并入聚合；失败行忽略 + 告警（§1.3 连带行为矩阵）
    #[cfg(feature = "mcp")]
    let mcp_svc = {
        let svc = Arc::new(mcp_admin::McpAdminService::new(
            db.clone(),
            Some(Arc::new(mcp_admin::KernelMcpRuntime)),
            bus.clone(),
            key.clone(),
        ));
        let (configs, failed) = svc
            .load_enabled_configs(default_tenant)
            .await
            .unwrap_or_default();
        for slug in &failed {
            tracing::warn!(slug = %slug, "mcp 配置解密失败，已忽略挂载");
        }
        for cfg_m in &configs {
            match mcp::build_toolset(cfg_m).await {
                Ok(ts) => members.push(ts),
                Err(e) => tracing::warn!(
                    slug = %cfg_m.slug,
                    error = %e,
                    "mcp toolset 挂载失败，已忽略"
                ),
            }
        }
        Some(svc)
    };
    let tools_set: Arc<dyn adk_core::Toolset> = Arc::new(CombinedToolset { members });
    #[cfg(feature = "attachments")]
    let artifacts = Some(Arc::new(artifact::ArtifactService::new(
        storage.clone(),
        db.clone(),
    )));
    // agent 能力（恒开）：完整 AgentDeps（契约 B 十字段）
    let agent = Arc::new(agent::AgentService::new(agent::AgentDeps {
        db: db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(
            db.clone(),
            storage.clone(),
        )),
        sessions: Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), storage.clone()),
        )),
        resolver,
        tools: tools_set,
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util_redact::Redactor::new(),
        )),
        approvals: Some(approval_gate.clone() as Arc<dyn tools::ApprovalStore>),
        leases: Arc::new(agent::StoreSessionLease::new(lease_store)),
        approval_timeout: std::time::Duration::from_secs(120),
    }));
    // ⑧ http 组装（能力清单随 feature 收敛；agent/auth 恒在）
    let mut capabilities = vec!["agent".to_string(), "auth".to_string()];
    #[cfg(feature = "mcp")]
    capabilities.push("mcp".into());
    #[cfg(feature = "attachments")]
    capabilities.push("attachments".into());
    #[cfg(feature = "audit")]
    capabilities.push("audit".into());
    #[cfg(feature = "approval")]
    capabilities.push("approval".into());
    #[cfg(feature = "sandbox")]
    capabilities.push("sandbox".into());
    let static_dir = resolve_static_dir();
    // 审计装配直填（ledger ⑤）：server-core 直接依赖 audit crate 构造实现——
    // inventory 注册链是死路（trait 归属例外 + gc-sections 丢弃面），直填即直接链接；
    // 单实例双填（审查 M-2）：写入（audit）与检索（audit_query）指向同一份实现，
    // 双份构造只是徒增实例与句柄开销
    #[cfg(feature = "audit")]
    let audit_impl = Arc::new(audit::AuditRecorderImpl::new(db.clone()));
    let inner = http_api::state::Inner {
        cfg: cfg.clone(),
        db: db.clone(),
        cache,
        bus: bus.clone(),
        auth: auth.clone(),
        authz,
        sessions,
        // Inner.transcript 独立构造（TranscriptStore 不可 Clone，同上惯例）
        transcript: transcript::TranscriptStore::new(db.clone(), storage.clone()),
        key: key.clone(),
        agent: Some(agent),
        approval: Some(approval_gate),
        #[cfg(feature = "mcp")]
        mcp: mcp_svc,
        #[cfg(feature = "attachments")]
        artifacts,
        #[cfg(feature = "audit")]
        audit_query: Some(audit_impl.clone() as _),
        audit: Some(audit_impl as _),
        #[cfg(feature = "oidc")]
        oidc: None,
        // 测试支撑存储恒 None（生产装配；夹具形态见 http-api test_support，Task 13）
        test_storage: None,
        capabilities,
        static_dir: static_dir.clone(),
        embedded: cfg.server.listen.starts_with("127.0.0.1"),
        allowed_origins: resolve_allowed_origins(),
        runs: http_api::routes::RunRegistry::default(),
    };
    let state = http_api::AppState::from_inner(inner);
    let app = http_api::build_router(state.clone());
    // ⑨ 监听（127.0.0.1:0 = 随机端口，桌面内嵌模式）
    let listener = tokio::net::TcpListener::bind(&cfg.server.listen)
        .await
        .map_err(|e| util::AppError::Internal(format!("监听失败 {}: {e}", cfg.server.listen)))?;
    let addr = listener
        .local_addr()
        .map_err(|e| util::AppError::Internal(format!("获取监听地址失败：{e}")))?;
    tracing::info!(%addr, profile = ?cfg.profile, "服务启动");
    // ⑩ 服务循环 + §5.2 优雅关停（solo 语境的四步；cluster 专属步在第 6 份计划挂载）
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        // §5.2 第 1 步前置于 shutdown future 内（审查 I-1）：信号到达 → 先向全部活跃
        // 会话发取消（此刻 RunRegistry 仍持有活跃 run）→ shutdown future 完成，axum
        // 才开始排空存量连接。原实现把取消排在 serve_task.await 之后——axum graceful
        // 等全部连接关闭（SSE 长连接只能等自然结束），彼时注册表已随 run 收尾清空，
        // 遍历恒空集，取消不可达（死代码）
        let state_for_cancel = state.clone();
        let serve_task =
            axum::serve(listener, app.into_make_service()).with_graceful_shutdown(async move {
                run_shutdown.cancelled().await;
                cancel_active_sessions(&state_for_cancel.runs, |sid: uuid::Uuid| {
                    let agent = state_for_cancel.agent.clone();
                    Box::pin(async move {
                        if let Some(agent) = agent {
                            // tenant/owner 以 nil 占位：契约 A 的 cancel 寻址仅消费
                            // session_id（runtime 表键），tenant/owner 形参 V1 未参与
                            // 取消判定；未完成 run 由 agent 写 run_interrupted 中断标记
                            let _ = agent
                                .cancel(uuid::Uuid::nil(), uuid::Uuid::nil(), sid)
                                .await;
                        }
                    })
                })
                .await;
            });
        // 排空超时兜底（审查 I-1）：SSE 长连接不受 graceful 排空强制约束，超时后弃置
        // serve future 放弃等待——监听已关、存留连接随进程退出终止，防关停路径悬挂
        let result = match tokio::time::timeout(DRAIN_TIMEOUT, serve_task).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(
                    timeout_secs = DRAIN_TIMEOUT.as_secs(),
                    "优雅排空超时，存留连接强制终止"
                );
                Ok(())
            }
        };
        // —— §5.2 其余步（第 1 步取消已前置于排空窗口完成）——
        // 2. SSE 连接已随 http graceful 排空（或超时强退）
        // 3. 释放租约：LeaseGuard Drop 主动让渡（§5.2 第 3 步；租约凭据随 runtime
        //    条目持有，cancel 收尾即释放；此处的 store 引用仅保链接面）
        // 4. kv 退订（PubSub 订阅任务随 bus drop 终止）+ storage/db 连接收尾（Arc 归零）
        if let Err(e) = result {
            tracing::error!(error = %e, "服务循环异常退出");
        }
    });
    if let Ok(mut m) = tasks().lock() {
        m.insert(addr, task);
    }
    Ok(ServerHandle { addr, shutdown })
}

/// §5.2 排空超时兜底（审查 I-1）：SSE 长连接只能等自然结束，超时即放弃排空强退。
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// §5.2 第 1 步排空截止窗口（审查 I-1 提取）：遍历 run 注册表的活跃会话逐一执行取消
/// 动作，返回触达会话数。取消执行端参数化——生产装配传 AgentService::cancel 桥（serve
/// ⑩ 段），测试注入观测面直调断言取消可达。
async fn cancel_active_sessions(
    runs: &http_api::routes::RunRegistry,
    cancel: impl Fn(uuid::Uuid) -> futures::future::BoxFuture<'static, ()>,
) -> usize {
    let mut n = 0usize;
    for sid in runs.active_sessions() {
        cancel(sid).await;
        n += 1;
    }
    n
}

/// profile × 编译期 feature 校验（§5.5：配置 cluster 但未编译能力 → 加载期报错）。
fn check_compiled_features(cfg: &config::AppConfig) -> AppResult<()> {
    if matches!(cfg.profile, config::Profile::Cluster) && cfg!(not(feature = "cluster")) {
        return Err(util::AppError::Invalid(
            "配置 profile=cluster 但二进制未编译 cluster feature".into(),
        ));
    }
    Ok(())
}

/// 静态目录解析：环境变量 ADK_WEB_DIST 覆盖，默认 apps/web/dist（相对 cwd）；
/// 不存在时告警不报错（设计 §1.2 bins/server 行为）。
fn resolve_static_dir() -> Option<std::path::PathBuf> {
    let dir = std::env::var("ADK_WEB_DIST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("apps/web/dist"));
    if dir.is_dir() {
        Some(dir)
    } else {
        tracing::warn!(path = %dir.display(), "前端 dist 不存在，跳过静态托管（仅 API 服务）");
        None
    }
}

/// 服务器模式 Origin 白名单：ADK_ALLOWED_ORIGINS（逗号分隔）注入；内嵌模式不设 CORS
/// （http-api cors_layer 按 embedded/空表收敛），本解析只服务 B/S 部署形态。
fn resolve_allowed_origins() -> Vec<String> {
    std::env::var("ADK_ALLOWED_ORIGINS")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 工具聚合（ledger ①⑨）：builtin 注册表（shell 执行经沙箱桥）+ mcp toolsets 的
// 组合视图；shell 类工具经审批过滤视图包装
// ---------------------------------------------------------------------------

/// 工具工作区根（审查 I-2 登记）：V1 桌面单用户形态，全部会话的工具共享同一临时
/// 目录 root——B/S 多用户部署下这是已知的跨用户共享面。分域 root 须按会话/属主隔离
/// 工作目录，而工具执行层当前无会话上下文，需要 AgentDeps → 工具层的会话贯通改造
/// （第 6 份/集群计划的前置债务）；本轮只登记，不改结构。
fn tool_workspace_root() -> std::path::PathBuf {
    std::env::temp_dir().join("adk-agent-workspace")
}

/// 内置工具装配：builtin build_registry（code 五件套/shell/ask_user/env_probe），
/// shell 执行层接 SandboxShellExecutor（feature sandbox）——执行器缺席即无执行层，
/// 不注册无执行层的裸命令工具。
#[cfg(feature = "sandbox")]
fn build_builtin_toolset(
    storage: storage::ObjectStorage,
    _gate: Arc<approval::ApprovalGateImpl>,
) -> tools::ToolRegistry {
    let governor = Arc::new(tools::OutputGovernor::new(
        64 * 1024,
        util_redact::Redactor::new(),
    ));
    let registry = builtin_tools::build_registry(builtin_tools::BuiltinConfig {
        root: tool_workspace_root(),
        governor,
        shell: Some(Arc::new(sandbox::SandboxShellExecutor::new())),
    });
    let _ = storage; // 附件/产物域工具（V1 上传走 http 代理读，执行层不消费 storage）
    registry
}

/// 无沙箱 feature：shell 工具缺席（无执行层即不暴露裸命令工具），其余内置工具照常。
#[cfg(not(feature = "sandbox"))]
fn build_builtin_toolset(
    storage: storage::ObjectStorage,
    _gate: Arc<approval::ApprovalGateImpl>,
) -> tools::ToolRegistry {
    let governor = Arc::new(tools::OutputGovernor::new(
        64 * 1024,
        util_redact::Redactor::new(),
    ));
    let registry = builtin_tools::build_registry(builtin_tools::BuiltinConfig {
        root: tool_workspace_root(),
        governor,
        shell: None,
    });
    let _ = storage;
    registry
}

/// 审批过滤视图（ledger ①）：装配层只对 shell 类工具调三层裁决——tools() 产出时
/// 把 name=="shell" 的工具替换为 [`ApprovalShellTool`]（其余工具原样透传，不经裁决）。
struct ApprovalFilterToolset {
    name: &'static str,
    inner: Arc<dyn adk_core::Toolset>,
    gate: Arc<approval::ApprovalGateImpl>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for ApprovalFilterToolset {
    fn name(&self) -> &str {
        self.name
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| {
                if t.name() == "shell" {
                    Arc::new(ApprovalShellTool {
                        inner: t,
                        gate: self.gate.clone(),
                    }) as Arc<dyn adk_core::Tool>
                } else {
                    t
                }
            })
            .collect())
    }
}

/// 本地工具聚合器（L4 装配层薄类型）：builtin 注册表 + mcp toolsets 的 Toolset
/// 组合视图。只转发 tools(ctx)（成员各自消费 ctx），不复制工具实例。
struct CombinedToolset {
    members: Vec<Arc<dyn adk_core::Toolset>>,
}

#[async_trait::async_trait]
impl adk_core::Toolset for CombinedToolset {
    fn name(&self) -> &str {
        "combined"
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let mut out = Vec::new();
        for m in &self.members {
            if let Ok(mut t) = m.tools(ctx.clone()).await {
                out.append(&mut t);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// shell 工具审批包装（ledger ①）：装配层只对 shell 类工具调三层裁决
// ---------------------------------------------------------------------------

/// shell 工具的三层裁决包装：执行前经 approval::adjudicate_for（绑定 session/user
/// 的入口形态）——
/// · `Allow`（规则/沙箱白名单直判）→ 放行执行；
/// · `Deny`（deny 规则）→ 短路工具错误；
/// · `Ask` → 交 RunConfig 的确认桥（AdkConfirmationBridge 登记 pending + 轮询 REST
///   回填；超时 Deny）——桥自带 tenant/owner/session/run 归属（Task 13 ledger ②）。
struct ApprovalShellTool {
    inner: Arc<dyn adk_core::Tool>,
    gate: Arc<approval::ApprovalGateImpl>,
}

#[async_trait::async_trait]
impl adk_core::Tool for ApprovalShellTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    async fn execute(
        &self,
        ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        let cmd = args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        // adk 身份（identity_of 装配口径）：app_name=tenant、user_id=会话属主、
        // session_id=会话 UUID 字符串——回解析失败按非法请求拒绝（不进裁决）
        let (session_id, user_id) = match (
            uuid::Uuid::parse_str(ctx.session_id()),
            uuid::Uuid::parse_str(ctx.user_id()),
        ) {
            (Ok(s), Ok(u)) => (s, u),
            _ => {
                return Err(adk_tool_error(
                    "会话/用户身份串非法，shell 审批裁决不可执行",
                ));
            }
        };
        match self
            .gate
            .adjudicate_for(session_id, user_id, self.inner.name(), &cmd)
            .await
        {
            Ok(approval::Verdict::Allow) => self.inner.execute(ctx, args).await,
            Ok(approval::Verdict::Deny(reason)) => {
                Err(adk_tool_error(&format!("shell 命令被规则拒绝：{reason}")))
            }
            Ok(approval::Verdict::Ask) => {
                let handler = ctx
                    .run_config()
                    .and_then(|c| c.tool_confirmation_handler.clone())
                    .ok_or_else(|| {
                        adk_tool_error("审批未启用，shell 命令需要人工确认而确认通道缺席")
                    })?;
                let request = adk_core::ToolConfirmationRequest {
                    tool_name: self.inner.name().to_string(),
                    function_call_id: Some(ctx.function_call_id().to_string()),
                    args,
                    acting: None,
                    origin: None,
                    evidence: Vec::new(),
                };
                match handler.decide(&request).await? {
                    adk_core::ToolConfirmationDecision::Approve => {
                        self.inner.execute(ctx, request.args).await
                    }
                    adk_core::ToolConfirmationDecision::Deny => {
                        Err(adk_tool_error("shell 命令被人工拒绝"))
                    }
                }
            }
            Err(e) => Err(adk_tool_error(&format!("shell 审批裁决失败：{e}"))),
        }
    }
}

/// 工具层错误构造（Tool 组件 Unavailable——执行层不可达/被拒，非模型错误）。
fn adk_tool_error(message: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::Unavailable,
        "tool.shell.denied",
        message.to_string(),
    )
}

// ---------------------------------------------------------------------------
// 沙箱 gate 桥（ledger ⑥）：approval 第三层管线的白名单直判注入
// ---------------------------------------------------------------------------

#[cfg(feature = "sandbox")]
struct SandboxGateBridge {
    exec: sandbox::SandboxExecutor,
}

#[cfg(feature = "sandbox")]
impl SandboxGateBridge {
    fn new() -> Self {
        Self {
            exec: sandbox::SandboxExecutor::current(),
        }
    }
}

#[cfg(feature = "sandbox")]
impl approval::SandboxGate for SandboxGateBridge {
    fn can_sandbox(&self, _tool: &str, cmd: &str) -> bool {
        // 三重判定收口在 allows_direct：复合命令先验 → 白名单 → 后端真沙箱
        //（sandboxed=true）；Windows 占位后端恒 false——占位降级直执不得与白名单
        // 直放同时放开（fail-closed 交 Ask 人工裁决）
        self.exec.allows_direct(cmd)
    }
}

// ---------------------------------------------------------------------------
// solo kv 后端 shim：kv-memory 的 Cache/PubSub 双实现聚合（计划 2 提供分体类型，
// 单一 MemoryKv 聚合形态由本 shim 补齐）。
// ---------------------------------------------------------------------------

mod kv_memory_shim {
    /// Cache<String,String> + PubSub 双 trait 聚合（分体成员各自实现，转发语义）。
    pub struct MemoryKv {
        cache: kv_memory::MemoryCache<String, String>,
        pubsub: kv_memory::MemoryPubSub,
    }

    impl MemoryKv {
        pub fn new() -> Self {
            Self {
                cache: kv_memory::MemoryCache::new(1024),
                pubsub: kv_memory::MemoryPubSub::new(64),
            }
        }
    }

    impl Default for MemoryKv {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait::async_trait]
    impl kv_core::Cache<String, String> for MemoryKv {
        async fn get(&self, key: &String) -> util::AppResult<Option<String>> {
            self.cache.get(key).await
        }

        async fn set_with_ttl(
            &self,
            key: String,
            value: String,
            ttl: std::time::Duration,
        ) -> util::AppResult<()> {
            self.cache.set_with_ttl(key, value, ttl).await
        }
    }

    #[async_trait::async_trait]
    impl kv_core::PubSub for MemoryKv {
        async fn publish(&self, channel: &str, payload: &[u8]) -> util::AppResult<()> {
            self.pubsub.publish(channel, payload).await
        }

        async fn subscribe(&self, channel: &str) -> util::AppResult<kv_core::Subscription> {
            self.pubsub.subscribe(channel).await
        }
    }
}

// ---------------------------------------------------------------------------
// 审查修复轮补测（I-1）：关停取消窗口——提取的全量取消函数经注册表占坑直调验证
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::cancel_active_sessions;

    /// 注册表占坑两个会话 → 直调 cancel_active_sessions（观测面收集触达会话）→
    /// 断言每个占坑会话都进入取消窗口。原实现把取消排在 serve_task.await 之后，
    /// 彼时注册表已清空、遍历恒空集（死代码）；提取函数是信号到达窗口（shutdown
    /// future 内、axum 排空之前）的执行体，单测直调断言取消可达。
    #[tokio::test]
    async fn cancel_active_sessions_reaches_every_registered_session() {
        let runs = http_api::routes::RunRegistry::default();
        let s1 = uuid::Uuid::now_v7();
        let s2 = uuid::Uuid::now_v7();
        runs
            .register_or_fail(s1, uuid::Uuid::now_v7())
            .ok()
            .unwrap_or_else(|| panic!("占坑 s1 失败"));
        runs
            .register_or_fail(s2, uuid::Uuid::now_v7())
            .ok()
            .unwrap_or_else(|| panic!("占坑 s2 失败"));
        let observed: std::sync::Arc<std::sync::Mutex<Vec<uuid::Uuid>>> = Default::default();
        let record = observed.clone();
        let n = cancel_active_sessions(&runs, move |sid: uuid::Uuid| {
            let record = record.clone();
            Box::pin(async move {
                if let Ok(mut g) = record.lock() {
                    g.push(sid);
                }
            })
        })
        .await;
        assert_eq!(n, 2, "两个占坑会话全部进入取消窗口");
        let hits = observed.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(
            hits.contains(&s1) && hits.contains(&s2),
            "每个占坑会话都被取消触达，取消窗口不可跳过"
        );
    }

    /// 空注册表：零触达即零遍历（关停窗口无活跃 run 时为无害空转）。
    #[tokio::test]
    async fn cancel_active_sessions_no_active_run_is_noop() {
        let runs = http_api::routes::RunRegistry::default();
        let n = cancel_active_sessions(&runs, |_| Box::pin(async {})).await;
        assert_eq!(n, 0, "无活跃 run 时取消窗口空转");
    }
}
