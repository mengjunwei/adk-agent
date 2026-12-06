//! 软收尾 wrapper（best-practices §2.2，P1-1）：捕获两类终局错误后追加
//! 一次禁工具纯文本总结 run（复用同一 session 的 InvocationContext）。
//!
//! 证据：llm_agent.rs:4471-4477（超限 yield Err）、5324-5334（空轮 yield Err）——
//! 两处均不经 recover_model_error（5972-5992）→ invocation_hooks（PlatformHooks）
//! 拦不住，本层是唯一捕获点，两机制正交（hooks 管模型调用失败，wrapper 管迭代终局）。
//!
//! 取消语义：Runner cancel 时整条流被 drop（async_stream 生成器回收），收尾轮
//! 自然跳过——取消场景不花额外模型调用。
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_core::{AdkError, Agent, Content, EventStream, InvocationContext, Llm};
use async_stream::stream;
use futures::StreamExt;

/// 收尾指令（finisher 无工具，模型只能以文本交代进展与结论）。
/// 语言跟随用户：由模型按会话语言自行处理，指令本身统一英文。
pub const SOFT_FINISH_INSTRUCTION: &str = "\
Your previous turn was interrupted by the iteration limit or an empty model response. \
Based on the information already in this session, reply to the user with one concise plain-text message covering: current progress, completed steps, and recommended next steps. \
Do not attempt to call any tools.";

/// 两类软终局错误判定：空轮按 code 精确匹配；超限的 code 无区分度
///（agent.legacy，error.rs:429-431），按 message 两端形态识别。
pub fn is_terminal_soft_failure(e: &AdkError) -> bool {
    if e.code == "model.empty_response" {
        return true;
    }
    e.message.starts_with("Max iterations (") && e.message.ends_with("exceeded")
}

/// 薄 wrapper：委托 inner（带工具的内置 LlmAgent），软终局时以 finisher
///（同名无工具 LlmAgent）收尾。官方 Wrapper 模式：sub_agents 返回空
///（agent.rs:442-468 示例），close/prewarm 因默认遍历不触达 inner 而显式委托。
pub struct SoftFinishAgent {
    name: String,
    description: String,
    inner: Arc<dyn Agent>,
    finisher: Arc<dyn Agent>,
}

impl SoftFinishAgent {
    pub fn wrap(inner: Arc<dyn Agent>, model: Arc<dyn Llm>) -> util::AppResult<Arc<Self>> {
        let name = inner.name().to_string();
        let finisher = LlmAgentBuilder::new(name.clone()) // 同名：事件 author 一致
            .model(model)
            .instruction(SOFT_FINISH_INSTRUCTION)
            .build()
            .map_err(|e| {
                util::AppError::Internal(format!("软收尾 agent 构造失败：{} {}", e.code, e.message))
            })?; // 仅 model 必填（llm_agent.rs:1949）；不传 toolset 即零工具
        Ok(Arc::new(Self {
            description: inner.description().to_string(),
            name,
            inner,
            finisher: Arc::new(finisher),
        }))
    }
}

#[async_trait::async_trait]
impl Agent for SoftFinishAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    fn profile(&self) -> adk_core::AgentProfile {
        self.inner.profile()
    }

    fn allows_transfer_to_parent(&self) -> bool {
        self.inner.allows_transfer_to_parent()
    }

    fn allows_transfer_to_peers(&self) -> bool {
        self.inner.allows_transfer_to_peers()
    }

    fn capabilities(&self) -> adk_core::AgentCapabilities {
        self.inner.capabilities()
    }

    async fn close(&self) {
        self.inner.close().await;
        self.finisher.close().await;
    }

    async fn prewarm(&self) -> adk_core::Result<()> {
        self.inner.prewarm().await?;
        self.finisher.prewarm().await
    }

    async fn screen_user_input(&self, content: &Content) -> adk_core::Result<Option<Content>> {
        self.inner.screen_user_input(content).await
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
        let inner = Arc::clone(&self.inner);
        let finisher = Arc::clone(&self.finisher);
        let s = stream! {
            let mut inner_stream = match inner.run(ctx.clone()).await {
                Ok(s) => s,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };
            let mut soft_error: Option<AdkError> = None;
            while let Some(item) = inner_stream.next().await {
                let soft = match &item {
                    Err(e) => is_terminal_soft_failure(e),
                    Ok(_) => false,
                };
                if soft {
                    soft_error = item.err();
                    break; // 吞下软终局错误，改由 finisher 收尾
                }
                yield item;
            }
            // 内层流被取消（Runner drop）时不会到达此处——收尾轮自然跳过。
            if let Some(first) = soft_error {
                let mut original = Some(first);
                match finisher.run(ctx).await {
                    Ok(mut fin_stream) => {
                        let mut forwarded = false;
                        while let Some(item) = fin_stream.next().await {
                            match item {
                                Ok(ev) => {
                                    forwarded = true;
                                    yield Ok(ev);
                                }
                                Err(fe) => {
                                    tracing::warn!(error = %fe.message, "收尾轮失败，回退原始软终局错误");
                                    if let Some(e) = original.take() {
                                        yield Err(e);
                                    }
                                    forwarded = true;
                                    break;
                                }
                            }
                        }
                        // 收尾轮零转发（空流）时回退原始软终局错误
                        if !forwarded && let Some(e) = original.take() {
                            yield Err(e);
                        }
                    }
                    Err(fe) => {
                        tracing::warn!(error = %fe.message, "收尾轮启动失败，回退原始软终局错误");
                        if let Some(e) = original.take() {
                            yield Err(e);
                        }
                    }
                }
            }
        };
        Ok(Box::pin(s))
    }
}
