//! LlmAgent + Runner 装配（唯一入口；模型变化时整套重建）。
use std::sync::Arc;
use std::time::Duration;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_core::callbacks::{BaseEventsSummarizer, EventsCompactionConfig};
use adk_core::{IntraCompactionConfig, Llm};
use adk_runner::{Runner, compaction::CompactionConfig};
use adk_session::SessionService;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::compaction::{build_context, build_events, build_intra};

/// max_iterations 装配默认值（全仓单源，消费方禁止再写字面量防漂移）：
/// 旧值 8 步硬顶掐死「装依赖+写码+调试」类长任务（owner 实证），owner 改定
/// 500——与 Claude Code 类产品的单回合步数预算同量级。消费方：native_kernel/executor.rs
/// 装配与 server-core goal 链（TeamRunnerProvider）。软收尾链
///（soft_finish::is_terminal_soft_failure）按「Max iterations (N) exceeded」
/// message 两端形态识别超限错误，与数值无关——超 500 步仍软收尾
///（tests/soft_finish_test.rs 超限端到端锁定）。
pub const DEFAULT_MAX_ITERATIONS: u32 = 500;

/// 一次装配所需的全部输入。
///
/// 不实现 Clone：`CompactionConfig.strategy` 为 `Box<dyn CompactionStrategy>`
/// 不可克隆；需要多份时重新构造（见 builder_test 的 make_ctx）。
pub struct AgentBuildContext {
    pub app_name: String,
    pub agent_name: String,
    pub instruction: String,
    pub model: Arc<dyn Llm>,
    pub tools: Arc<dyn adk_core::Toolset>,
    /// 迭代硬顶（框架 llm_agent.rs 超限 yield Err「Max iterations (N) exceeded」）。
    /// 装配默认取 [`DEFAULT_MAX_ITERATIONS`]；显式传小值仅限测试。
    pub max_iterations: u32,
    pub tool_timeout: Duration,
    pub intra: Option<IntraCompactionConfig>,
    pub events_compaction: Option<EventsCompactionConfig>,
    pub context_compaction: Option<CompactionConfig>,
    /// 主动压缩 processor（best-practices §3.7 层 2）：Some 时每轮模型调用前
    /// 检查占用，超阈值 LLM 摘要替换 turn 历史（在 runner compactor 之前，
    /// 阈值必须低于 runner 的 0.8×窗口才有意义）。None=不启用（runner 兜底）。
    pub summarizing_history_compactor:
        Option<crate::history_compactor::SummarizingHistoryProcessor>,
    /// 无人值守 run store（goal P1 Task 5，AgentDeps 经 service::build_context 透传）：
    /// Some 时 build_runner 挂 `durable_run_store`（adk-runner builder.rs:531 一行挂点）；
    /// None=不挂（attended 在线路径，语义不变）。
    pub durable_runs: Option<Arc<dyn adk_core::DurableRunStore>>,
    /// 记忆挂点（`[memory]` 域，memory 装配模块产出）：Some 时 build_runner 挂
    /// `memory_service`（adk-runner builder.rs:277 一行挂点）——Runner 经
    /// invocation_ctx.with_memory 暴露给工具面（search_memory/add）。适配器在
    /// assemble 段构造期绑定租户/属主身份（memory_identity 隔离映射 V1）；
    /// None=不挂（enabled=false 零泄漏缺省）。
    pub memory: Option<Arc<dyn adk_core::Memory>>,
    /// 会话 thinkingLevel 解析出的 typed effort：Some 时每轮模型请求经
    /// before_model_callback 写入 `GenerateContentConfig.effort`（typed 字段）；
    /// None=不改写请求 config（provider 客户端默认）。
    pub thinking_effort: Option<adk_core::Effort>,
    /// 反思注入插件（`[retry_reflect]` 域，retry_reflect 模块产出）：Some 时
    /// build_agent 经 `enhanced_plugin` 注册到 enhanced-plugins 管线——工具失败
    /// 结果改写为反思提示（模型自纠重试）；None=不注册（kill switch 默认档）。
    pub retry_reflect: Option<crate::retry_reflect::RetryReflectPluginHandle>,
    /// 视觉能力（item 186 期A 防线）：false 时挂 before_model_callback 视觉防线——
    /// 请求 contents 携带图片 InlineData（入口门后 steer/工具生成的漏网图）→ Skip
    /// 短路模型调用并回明确指引文案（镜像 ImagePrivacyGuardrail before_model_callback
    /// 同挂点形态）。true/缺省不挂（视觉模型零改写）。零本地推理约束（owner
    /// 2026-12-28）：本防线只判「建档是否声明吃图」，视觉生成/推理恒走远程 provider。
    pub vision: bool,
    /// 视觉出站防线（item 186 期C1 接口反转）：L3 装配段经 VisionGuardFactory
    /// 构造的 adk-vision ImagePrivacyGuardrail callback——每次模型调用前对请求
    /// 图像 part 过 EgressGate（默认 allow 只记审计，与镜像默认一致）。None =
    /// 域关闭/工厂缺席（零改动）。
    pub pre_model_guard: Option<adk_core::callbacks::BeforeModelCallback>,
}

impl AgentBuildContext {
    /// 记忆挂点接线（consume 式，AgentBuildContext 不可 Clone）：Some 时
    /// build_runner 挂 memory_service。仅 Runner 侧消费（agent 侧无需记忆）。
    pub fn with_memory(mut self, memory: Option<Arc<dyn adk_core::Memory>>) -> Self {
        self.memory = memory;
        self
    }
}

impl AgentBuildContext {
    /// 用默认压缩档装配（供 Task 8/9 测试与 serve 复用）。
    pub fn default_parts(
        summarizer: Arc<dyn BaseEventsSummarizer>,
    ) -> (
        Option<IntraCompactionConfig>,
        Option<EventsCompactionConfig>,
        Option<CompactionConfig>,
    ) {
        (
            Some(build_intra(10, 3)),
            Some(build_events(20, 5, summarizer)),
            Some(build_context(60_000, 3)),
        )
    }
}

/// 构造 LlmAgent（工具经 Toolset 注入；工具级确认由工具侧 tool_confirmation 触发，
/// agent 级 policy 保持镜像默认 Never，避免与 PerTool 元组变体的语义混淆）。
pub async fn build_agent(ctx: AgentBuildContext) -> AppResult<LlmAgent> {
    // 证据：adk-agent/src/llm_agent.rs:1069-1816（builder 方法名）
    // environment 层拼接（best-practices §10.1 environment 项）：基础指令 +
    // OS/shell/runtime 探测（进程级 stable——OnceCell 探测一次不击穿缓存前缀）。
    // builder 内部拼装，公开 API 不变（批次 4 协商边界）。
    let instruction = crate::prompts::compose_instruction(&ctx.instruction).await;
    let mut builder = LlmAgentBuilder::new(ctx.agent_name.clone())
        .model(ctx.model.clone())
        .instruction(instruction)
        .toolset(ctx.tools.clone())
        .max_iterations(ctx.max_iterations)
        .tool_timeout(ctx.tool_timeout);
    // 循环守卫（借鉴 harness §7.13）：每轮模型调用前检查本回合工具调用窗口，
    // 命中循环即终止本回合（HistoryProcessor 错误语义——「An error ends the turn
    // with that error」）。先于 compactor 注册 = 先执行，短路无谓摘要。
    builder = builder.history_processor(crate::loop_guard::LoopGuard::default().into_processor());
    // 主动压缩（best-practices §3.7 层 2）：先于 runner compactor 执行（每轮
    // 模型调用前），摘要替换 turn 历史；None 时不挂（runner 阈值兜底）。
    if let Some(compactor) = ctx.summarizing_history_compactor {
        builder = builder.history_processor(compactor.into_processor());
    }
    // 会话思考档位 typed effort 下发（④ 接通）：排在 FC/FR 归一化之后，
    // 每次模型请求写入 typed `GenerateContentConfig.effort`（非 extensions）。
    if let Some(effort) = ctx.thinking_effort {
        builder =
            builder.before_model_callback(crate::thinking::effort_before_model_callback(effort));
    }
    // 反思注入（`[retry_reflect]` 域）：enhanced-plugins 管线 after_tool_call 钩子，
    // 工具失败改写为反思提示（模型自纠重试；拒决感知包装在 retry_reflect 模块）。
    // 插件计数按 invocation 隔离、单实例服务全部会话，装配期单例共享。
    if let Some(plugin) = ctx.retry_reflect {
        builder = builder.enhanced_plugin(plugin);
    }
    // 视觉防线（item 186 期A，与 effort callback 并排）：非视觉模型的请求 contents
    // 出现图片 InlineData（steer 多模态/工具结果注入的漏网图——入口门只看本次 run
    // 的附件）→ Skip 短路模型调用（零 provider 流量），以指引文案收口本回合。历史
    // 重建回灌的旧图同样命中——保守语义（该会话在非视觉模型下不可继续带图历史，
    // 文案指路换模型），防止神秘 400 直达用户。
    if !ctx.vision {
        builder =
            builder.before_model_callback(crate::vision::vision_defense_before_model_callback());
    }
    // 视觉出站防线（期C1，与防线 callback 并排）：图像 part 过 EgressGate
    //（默认 allow 只记审计；规则 deny/ask 由配置面决定）——先于 FC/FR 归一化。
    if let Some(guard) = ctx.pre_model_guard {
        builder = builder.before_model_callback(guard);
    }
    let builder = builder
        // 请求级 FC/FR 配对归一化（best-practices §2.4）：历史裁剪/压缩残留的孤儿对
        // 会触发严格 provider 400；Continue 语义只替换本次请求、不写回持久历史。
        .before_model_callback(Box::new(|_ctx, mut request| {
            Box::pin(async move {
                crate::normalize::normalize_function_pairs(&mut request.contents);
                Ok(adk_core::callbacks::BeforeModelResult::Continue(request))
            })
        }))
        // 工具失败真因回灌模型面（item178 三连败①的可见性腿）：框架默认只给
        // `tool 'x' failed: <category> (<code>)` 空壳——模型全程盲飞（不知道为何
        // 失败就重选/盲重试，浪费轮次），retry_reflect 反思注入拿到的也是同一
        // 脱敏 payload，反思无从谈起。开启后非拒绝类错误消息直达模型
        //（tool_error_response expose 臂；拒绝类本就附带 reason（500 字截断）、
        // invalid_arguments 本就透传——两者不受此开关影响；expose 臂消息无框架
        // 截断，长度由我方工具错误消息自限——webfetch 文案+URL ≤2K、shell/MCP
        // 上游错误自有边界）。goal 链同口径在 server-core
        // TeamRunnerProvider::runner_for。
        .expose_tool_error_messages(true)
        // 审批拒绝原因回灌模型（①-D1 拒绝侧：operator note / 规则 reason 不被脱敏成纯错误码）
        .on_tool_error(crate::hooks::approval_tool_error_callback());
    builder
        .build()
        .map_err(|e| AppError::Internal(format!("LlmAgent 构造失败：{} {}", e.code, e.message)))
}

/// 构造 Runner（压缩配置 + 会话服务 + 平台兜底钩子；approval_store 用 adk 宽接口，L3 直接实现）。
pub async fn build_runner(
    agent: Arc<dyn adk_core::Agent>,
    session_service: Arc<dyn SessionService>,
    ctx: AgentBuildContext,
) -> AppResult<Runner> {
    // 证据：adk-runner/src/builder.rs:60-657（typestate builder）、runner.rs:458-562（RunnerConfig 字段）
    // RunConfig.invocation_hooks：PlatformHooks 全租户兜底（模型失败体面终答 / 工具失败
    // 回填），其余字段取框架默认（adk-core context.rs:1948 RunConfig::default）。
    // record_payloads=true（item178 三连败①的日志可见性腿）：框架默认 false 把
    // tool_error 警报的 message 打成 "[omitted: set RunConfig::record_payloads ...]"
    // 占位——生产 server.log 只见 tool.web_fetch.failed unavailable，真因不可见
    // （实录 07:45:45Z）。开启后错误消息随 warn 日志透出（2048B 截断护栏），
    // 载荷 JSON 只进 debug 级 tool_result 日志且同样截断——生产 info 级不落，
    // 与 span 内容面（adk_telemetry capture_content 独立开关）互不影响。
    // 四生产构造点同口径：native_kernel/executor.rs:661/994、server-core goal runner_for。
    let run_config = adk_core::RunConfig {
        invocation_hooks: vec![Arc::new(crate::hooks::PlatformHooks::new())],
        record_payloads: true,
        ..adk_core::RunConfig::default()
    };
    let mut b = Runner::builder()
        .app_name(ctx.app_name.clone())
        .agent(agent)
        .session_service(session_service)
        .run_config(run_config);
    if let Some(intra) = ctx.intra {
        b = b.intra_compaction_config(intra);
    }
    if let Some(ec) = ctx.events_compaction {
        b = b.compaction_config(ec);
    }
    if let Some(cc) = ctx.context_compaction {
        // feature context-compaction 门控（根 Cargo.toml 已启用）
        b = b.context_compaction(cc);
    }
    // 无人值守挂点（goal P1 Task 5）：挂上后 Runner::interrupt 直通 request_cancel
    // 该会话未完结 durable runs（adk-runner runner.rs:3027）——goal 消费端零改动的前提
    if let Some(store) = ctx.durable_runs {
        b = b.durable_run_store(store);
    }
    // 记忆挂点（`[memory]` 域）：挂上后 Runner 经 invocation_ctx.with_memory 把
    // search_memory/add 暴露给工具面（adk-runner runner.rs:1339）——身份绑定在
    // 适配器构造期完成（memory_identity 隔离映射，V1 纯关键词零 EmbeddingProvider）
    if let Some(memory) = ctx.memory {
        b = b.memory_service(memory);
    }
    b.build()
        .map_err(|e| AppError::Internal(format!("Runner 构造失败：{} {}", e.code, e.message)))
}

/// 模型变化判定（runtime 重建触发条件）。
pub fn model_changed(current: Option<Uuid>, resolved: Uuid) -> bool {
    current != Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::DEFAULT_MAX_ITERATIONS;

    /// 默认值锁（小票修复回归：8 步硬顶掐死长任务→owner 改定 500）——防消费方
    /// 再写死字面量回漂（executor/server-core 均引用本常量，编译期单源）。
    #[test]
    fn default_max_iterations_is_long_task_budget() {
        assert_eq!(
            DEFAULT_MAX_ITERATIONS, 500,
            "装配默认迭代硬顶应为 500（长任务预算：装依赖+写码+调试）"
        );
    }
}
