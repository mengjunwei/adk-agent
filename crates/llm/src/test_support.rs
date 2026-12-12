//! 离线 mock：脚本回放 LlmResponse 序列 + 录制 LlmRequest（CI 不烧真钱，设计 §6.2）。
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use adk_core::{Llm, LlmRequest, LlmResponse, LlmResponseStream};
use futures::StreamExt;
use futures::stream;

pub struct MockLlm {
    name: String,
    scripts: Mutex<VecDeque<Vec<LlmResponse>>>,
    recorded: Mutex<Vec<LlmRequest>>,
    /// 相邻回放 chunk 间的注入延迟（0 = 不延迟）：
    /// 给 run 侧在"partial 已发、final 未回"的窗口里做 steer/cancel 留时间。
    chunk_delay: Duration,
    /// 指定轮次注入的上游错误（键 = 轮次序号 0 起，按调用次序计）：
    /// generate_content 直接 Err（宿主 pump 的流内错误通道——流已建立、Runner 的
    /// user turn 已写入）。测失败路径用户消息持久化的查重面。
    error_at: Mutex<HashMap<usize, adk_core::AdkError>>,
}

impl MockLlm {
    /// 脚本按调用次序消耗；耗尽后返回空流（无 turn_complete → 调用方按上游故障处理）。
    pub fn new(name: impl Into<String>, scripts: Vec<Vec<LlmResponse>>) -> Self {
        Self {
            name: name.into(),
            scripts: Mutex::new(scripts.into()),
            recorded: Mutex::new(Vec::new()),
            chunk_delay: Duration::ZERO,
            error_at: Mutex::new(HashMap::new()),
        }
    }

    /// 设置相邻 chunk 间的延迟（测 steer/cancel 的活跃窗口用）。
    pub fn with_chunk_delay(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    /// 注入指定轮次的上游错误（0 起按调用次序计；该轮 generate_content 直接 Err）。
    pub fn with_error_at_turn(mut self, turn: usize, err: adk_core::AdkError) -> Self {
        self.error_at
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(turn, err);
        self
    }

    /// 取回录制到的全部请求（断言 steer 注入 / 工具回填等）。
    pub fn recorded(&self) -> Vec<LlmRequest> {
        self.recorded
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl Llm for MockLlm {
    fn name(&self) -> &str {
        &self.name
    }

    async fn generate_content(
        &self,
        req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        {
            let mut rec = self.recorded.lock().unwrap_or_else(|p| p.into_inner());
            rec.push(req);
            // 注入轮命中 → 该轮直接 Err（流内错误通道；removed 拿所有权不涉 Clone）
            let turn = rec.len() - 1;
            if let Some(e) = self
                .error_at
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&turn)
            {
                return Err(e);
            }
        }
        let script = self
            .scripts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default();
        let delay = self.chunk_delay;
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok)).then(
            move |item| async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                item
            },
        )))
    }
}

// ---- 全局 mock 注入（ProviderFactory::build 的 test-support 优先分支） ----

static DEFAULT_MOCK: Mutex<Option<std::sync::Arc<dyn Llm>>> = Mutex::new(None);

/// 注册全局默认 mock：此后 `ProviderFactory::build` 一律返回它（测试间用 `reset_default` 隔离）。
pub fn install_default(mock: std::sync::Arc<dyn Llm>) {
    *DEFAULT_MOCK.lock().unwrap_or_else(|p| p.into_inner()) = Some(mock);
}

/// 供 factory 内部取用（Arc clone，多次取用有效）。
pub(crate) fn default_mock() -> Option<std::sync::Arc<dyn Llm>> {
    DEFAULT_MOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 清除全局 mock（测试 teardown）。
pub fn reset_default() {
    *DEFAULT_MOCK.lock().unwrap_or_else(|p| p.into_inner()) = None;
}
