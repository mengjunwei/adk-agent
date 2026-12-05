//! 离线 mock：脚本回放 LlmResponse 序列 + 录制 LlmRequest（CI 不烧真钱，设计 §6.2）。
use std::collections::VecDeque;
use std::sync::Mutex;

use adk_core::{Llm, LlmRequest, LlmResponse, LlmResponseStream};
use futures::stream;

pub struct MockLlm {
    name: String,
    scripts: Mutex<VecDeque<Vec<LlmResponse>>>,
    recorded: Mutex<Vec<LlmRequest>>,
}

impl MockLlm {
    /// 脚本按调用次序消耗；耗尽后返回空流（无 turn_complete → 调用方按上游故障处理）。
    pub fn new(name: impl Into<String>, scripts: Vec<Vec<LlmResponse>>) -> Self {
        Self {
            name: name.into(),
            scripts: Mutex::new(scripts.into()),
            recorded: Mutex::new(Vec::new()),
        }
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
        self.recorded
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req);
        let script = self
            .scripts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default();
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok))))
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
