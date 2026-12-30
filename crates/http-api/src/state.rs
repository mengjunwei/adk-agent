//! 应用状态：全部域服务经此注入（DI 由 server-core 装配，http-api 只声明形态）。
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::Response;
use std::sync::Arc;
use uuid::Uuid;
pub struct Inner {
    pub cfg: config::AppConfig,
    pub db: db_core::Database,
    pub cache: Arc<dyn kv_core::Cache<String, String>>,
    pub bus: bus::EventBus,
    pub auth: Arc<auth::authn::AuthService>,
    pub authz: Arc<auth::authz::GrantsBook>,
    /// 组织管理服务（租户 / 团队 / 成员 / 角色）：路由解析归属团队、管理面写入经此。
    pub tenant_team: Arc<auth::authz::TenantTeamService>,
    pub sessions: Arc<session::SessionService>,
    pub transcript: transcript::TranscriptStore,
    pub key: Arc<dyn util::crypto::KeyProvider>,
    // 审批域恒开（设计 §1.3）：approve/ask-answer 直调 approval 域（P4 起 legacy
    // `AgentService` 已退役——审批回填不再经 agent 挂点）。
    pub approval: Option<Arc<approval::ApprovalGateImpl>>,
    #[cfg(feature = "mcp")]
    pub mcp: Option<Arc<mcp::admin::McpAdminService>>,
    /// skill 管理面挂点（二期 skill P2 Task 4：server-core 装配直填——装配接线
    /// 在 Task 5；None = 本节点未装配或 kill switch（cfg.skill.enabled=false）关，
    /// 端点统一 404 兜底（§1.3 连带行为矩阵）。enabled 且装配成功才上报
    /// wire::CAPABILITY_SKILL 能力位）
    #[cfg(feature = "skill")]
    pub skill: Option<Arc<skill::SkillAdminService>>,
    /// 插件管理服务（上传安装/启停/卸载级联；None = 本节点未装配，端点 404 兜底）。
    /// 非 feature 门控（与 server-core `plugin` 恒依赖一致），内部经 skill_admin/mcp_admin 挂点联动。
    pub plugin: Option<Arc<plugin::PluginService>>,
    #[cfg(feature = "attachments")]
    pub artifacts: Option<Arc<attachments::artifact::ArtifactService>>,
    /// 工具工作区根目录（后端联动批 4：产物抄送桥的读文件锚——write_file/
    /// edit_file 响应的 path 是工作区相对路径；server-core 装配经
    /// `tool_workspace_root()` 同源直填。None = 未装配产物桥抄送跳过）
    pub tool_workspace_root: Option<std::path::PathBuf>,
    /// 审计检索挂点（Task 13 解除死路：类型归本 crate trait 面 `AuditQueryProvider`，
    /// audit crate 实现并经 server-core 直填——http-api 不反向依赖 audit crate）
    pub audit_query: Option<Arc<dyn crate::audit::AuditQueryProvider>>,
    pub audit: Option<Arc<dyn crate::audit::AuditRecorder>>, // server-core 装配直填（ledger ⑤）
    /// scheduler 触发层（二期 P2）：管理面四端点映射 ScheduleStore trait；
    /// None = cfg.scheduler.enabled=false（端点统一"未启用"响应）
    pub schedules: Option<Arc<dyn adk_core::ScheduleStore>>,
    /// OIDC 实现方挂点（feature "oidc" 保字段编译；server-core 装配**恒 None**
    /// ——注入链未接线，挂点预留。None = 未配置，oidc_provider 恒 None 走未配置臂）
    #[cfg(feature = "oidc")]
    pub oidc: Option<Arc<dyn auth::authn::oidc::OidcProvider>>,
    /// 测试支撑夹具存储（Task 13 从 cfg 字段改恒有 Option：feature unification 下
    /// workspace --all-targets 会让 test-support 泄漏给所有 http-api 消费方——cfg
    /// 字段使 server-core 的 Inner 构造在无该 feature 时编译失败；生产装配恒 None）
    pub test_storage: Option<transcript::storage::ObjectStorage>,
    /// goal 无人值守运行时挂点（Task 9：server-core 装配直填；None = goal 未启用
    /// 或装配降级——端点走"未启用"兜底 404。enabled **且装配成功**才上报
    /// wire::CAPABILITY_GOAL 能力位（降级不上报——health 是能力探针，上报未装配
    /// 能力会误导前端），协议 v2 登记）
    pub goal: Option<crate::routes::goals::GoalRuntime>,
    /// 子代理域运行时挂点（subagent P3 Task 5：server-core 装配直填；None =
    /// SubagentSection.enabled=false 或装配降级——端点兜底 404，goal 同款裁决。
    /// enabled **且装配成功**才上报 wire::CAPABILITY_SUBAGENT 能力位，协议 v4）。
    pub subagents: Option<crate::routes::subagents::SubagentRuntime>,
    /// health 上报能力名清单（server-core 装配填；goal 无人值守经 wire::CAPABILITY_GOAL
    /// 常量追加，enabled 且装配成功（goal 挂点在）才上报——协议 v2 登记，装配接线
    /// 在 server-core assemble_http_state）
    pub capabilities: Vec<String>,
    pub static_dir: Option<std::path::PathBuf>,
    /// 桌面内嵌：仅 127.0.0.1，默认禁 CORS（§4.3）
    pub embedded: bool,
    pub allowed_origins: Vec<String>,
    /// 原生 DurableWorker 内核运行时（装配成功恒 Some——P5 起 native 是唯一执行路径；
    /// P4 起生产装配恒 Some——serve 入口对显式 false 拒绝启动，None 仅测试夹具形态）。
    pub native_kernel: Option<Arc<agent::native_kernel::NativeRuntime>>,
    /// 项目工作区清理挂点（item229 P3 硬删级联）：项目硬删行后同批删除其受管
    /// 工作区目录（`{data}/projects/{pid}` 主仓 + `{data}/worktrees/{pid}` 会话
    /// worktree 层）。server-core WorkspaceGlue 实现并装配直填（同 audit_query
    /// 直填惯例——http-api 不反向依赖 server-core）；None = 未装配（测试夹具
    /// 形态）——删除路由跳过级联（DB 行删除不受影响，目录或留维护面无主回收）。
    pub project_workspace_cleaner: Option<Arc<dyn ProjectWorkspaceCleaner>>,
}

/// 项目工作区清理协议面（item229 P3 硬删级联，D-2 裁定：目录同批硬删+审计）。
/// 实现方负责受管边界防误删（pid 段校验 + 数据根前缀校验 + 存在性检查）与
/// per-project 串行锁（与 acquire/维护互斥）；失败语义 = Err 上抛（DB 行已删，
/// 调用方只落审计与告警，不回滚不阻断删除响应）。
pub trait ProjectWorkspaceCleaner: Send + Sync {
    /// 同批删除项目受管工作区目录，返回清理报告（审计行 detail 数据源——只含
    /// 数据目录相对形态与计数，零宿主绝对路径出面，P2 锚化纪律）。
    fn purge_project(
        &self,
        project_id: Uuid,
    ) -> futures::future::BoxFuture<'static, util::AppResult<WorkspacePurgeOutcome>>;
}

/// 一次项目工作区清理的报告（审计/回执数据源；路径一律数据目录相对形态）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkspacePurgeOutcome {
    /// 主仓层（`projects/{pid}`）是否实际删除（false = 原不存在，幂等 no-op）。
    pub main_repo_removed: bool,
    /// 会话 worktree 层（`worktrees/{pid}`，含 `{sid}.meta`/`.tmp-writeback`）是否实际删除。
    pub worktree_layer_removed: bool,
    /// 删除的会话 worktree 目录数（`.meta`/临时区不计）。
    pub session_worktrees: usize,
}

#[derive(Clone)]
pub struct AppState {
    pub(crate) inner: Arc<Inner>,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl AppState {
    /// 装配/测试注入 native 运行时：须在 `AppState` 共享/build_router 前调用。
    /// 返回 `true` 表示注入成功；若 `AppState` 已被 clone 返回 `false`（不静默假注入）。
    pub fn inject_native_kernel(&mut self, rt: Arc<agent::native_kernel::NativeRuntime>) -> bool {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.native_kernel = Some(rt);
            true
        } else {
            false
        }
    }

    pub fn from_inner(inner: Inner) -> Self {
        Self {
            inner: Arc::new(inner),
        }
    }

    /// 置内嵌标记：仅装配期（Arc 独占）可写；共享后调用在 debug 构建断言失败
    /// （审查 M-3：静默忽略会掩盖装配顺序错误），release 保持原静默不变式。
    pub fn set_embedded(&mut self, embedded: bool) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "set_embedded 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(i) = exclusive {
            i.embedded = embedded;
        }
    }

    /// 置服务器模式 Origin 白名单：仅装配期（Arc 独占）可写，与 set_embedded 同款窗口。
    pub fn set_allowed_origins(&mut self, origins: Vec<String>) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "set_allowed_origins 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(i) = exclusive {
            i.allowed_origins = origins;
        }
    }

    /// OIDC 实现方读取（auth 端点回调判定"已配置/未配置"用；feature "oidc" 下存在）。
    #[cfg(feature = "oidc")]
    pub fn oidc_provider(&self) -> Option<Arc<dyn auth::authn::oidc::OidcProvider>> {
        self.oidc.clone()
    }

    /// 置 goal 运行时挂点：仅装配期（Arc 独占）可写，与 set_embedded 同款窗口
    /// （server-core 装配段直填；测试夹具经同款入口注入 GoalRuntime）。
    /// 测试支撑注入口：替换插件服务实例（自定义临时 plugins_dir 等场景）。
    pub fn set_plugin_service(&mut self, svc: Arc<plugin::PluginService>) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "set_plugin_service 需在 AppState 共享前调用"
        );
        if let Some(i) = exclusive {
            i.plugin = Some(svc);
        }
    }

    pub fn set_goal(&mut self, goal: crate::routes::goals::GoalRuntime) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "set_goal 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(i) = exclusive {
            i.goal = Some(goal);
        }
    }

    /// 置子代理域运行时挂点：仅装配期（Arc 独占）可写，与 set_goal 同款窗口
    /// （server-core 装配段直填；测试夹具经同款入口注入 SubagentRuntime）。
    pub fn set_subagents(&mut self, subagents: crate::routes::subagents::SubagentRuntime) {
        let exclusive = Arc::get_mut(&mut self.inner);
        debug_assert!(
            exclusive.is_some(),
            "set_subagents 需在 AppState 共享（clone/构建 router）前调用"
        );
        if let Some(i) = exclusive {
            i.subagents = Some(subagents);
        }
    }
}

/// Bearer 鉴权提取器：除 login/refresh/health 外全部端点使用（§4.1）。
pub struct Auth(pub auth::authn::AuthPrincipal);

impl FromRequestParts<AppState> for Auth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // RFC 6750：scheme 大小写不敏感（审查 M-5），token 原样透传
        let bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.split_once(' ')
                    .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                    .map(|(_, token)| token.to_string())
            });
        let Some(token) = bearer else {
            return Err(crate::error_map::error_response(
                util::AppError::Unauthenticated,
                &crate::error_map::new_trace_id(),
            ));
        };
        match state.auth.verify_access(&token).await {
            Ok(p) => Ok(Self(p)),
            Err(e) => Err(crate::error_map::error_response(
                e,
                &crate::error_map::new_trace_id(),
            )),
        }
    }
}
