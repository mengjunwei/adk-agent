//! web_fetch 工具壳：抓取执行器接口反转（L4 server-core WebFetchBridge 注入）。
//! 本层只做参数收口与输出治理——URL 校验/SSRF 门/重定向/小模型摘要管线全在
//! 实现方（管线规格对齐 ZCode WebFetch 逆向规格：markdown 转换 + 小模型按
//! prompt 回答 + 15 分钟缓存 + 跨域重定向返回重调）。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use util::AppResult;

use crate::OutputGovernor;

/// 重定向跳记录（手动重定向循环产出；cross-host 末跳不含在内）。
#[derive(Debug, Clone)]
pub struct RedirectHop {
    pub url: String,
    pub status: u16,
}

/// 抓取结果（bridge 产出，工具壳透传治理）。
#[derive(Debug, Clone)]
pub struct WebFetchOutput {
    pub url: String,
    pub final_url: String,
    pub status: u16,
    /// 模型可读正文：小模型答案 / 直返 markdown / 重定向与 HTTP 错误文案。
    pub result: String,
    pub cache_hit: bool,
    pub redirects: Vec<RedirectHop>,
    pub truncated: bool,
}

/// 抓取执行器（L4 `server_core::WebFetchBridge` 实现；接口反转同 ShellExecutor）。
/// 校验失败/SSRF 类 → Err（fail-closed）；HTTP 状态/跨域重定向 → Ok 模型可读文案。
#[async_trait::async_trait]
pub trait WebFetcher: Send + Sync {
    /// `tenant_id` 取自工具上下文 app_name（平台身份约定 `app_name = tenant_id`，
    /// 组织基座 Task 3.3）；`session_id` 取自工具上下文会话 id——收尾小模型
    /// 三级解析的会话锚（会话自绑供应商/模型优先，租户默认兜底。item178 修复：
    /// 恒传空锚导致租户未设默认模型时 web_fetch 必挂——会话必有模型而桥不认）。
    async fn fetch(
        &self,
        tenant_id: &str,
        session_id: &str,
        url: &str,
        prompt: &str,
    ) -> AppResult<WebFetchOutput>;
}

/// web_fetch 工具参数（双参必填——url 缺席无法成行，prompt 缺席退化为全文倾倒
/// 会放大上下文占用，均提前拦 tool.invalid_arguments 让模型自纠）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct WebFetchArgs {
    /// The URL to fetch content from (public http/https only).
    pub url: String,
    /// The prompt to answer against the fetched content.
    pub prompt: String,
}

/// 工具描述（对齐 ZCode WebFetch 描述原文，末条换成本仓审批口径；跨工具
/// 路由（web_fetch → browser_navigate 升级）住描述面不进系统提示——随工具
/// 自描述演进，全局提示词只留通用纪律）。
const DESCRIPTION: &str = "Fetch a public URL, convert the page to markdown, and answer `prompt` \
against it using a small fast model.\n\
\n\
- Fails on authenticated/private URLs — use an authenticated MCP tool or `gh` for those instead.\n\
- Fails on localhost and other hostnames without a dot; for a local server, use curl via Bash.\n\
- If the page has no extractable text (JavaScript shell or anti-bot page), use `browser_navigate` \
and the `browser_extract_*` tools instead.\n\
- HTTP is upgraded to HTTPS. Cross-host redirects are returned to you rather than followed; \
call again with the redirect URL.\n\
- Responses are cached for 15 minutes per URL.\n\
- Most domains require approval on first use; common documentation sites are preapproved.";

pub fn web_fetch_tool(
    fetcher: Arc<dyn WebFetcher>,
    governor: Arc<OutputGovernor>,
) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "web_fetch",
            DESCRIPTION,
            move |_ctx: Arc<dyn ToolContext>, args: Value| {
                let fetcher = fetcher.clone();
                let governor = governor.clone();
                async move {
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or_default();
                    let prompt = args
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    // 空参提前拦（对齐 shell.rs 口径：tool.invalid_arguments，模型可自纠）
                    if url.trim().is_empty() {
                        return Err(crate::builtin::err::input_err(
                            "web_fetch url 为空（模型侧参数缺失）",
                        ));
                    }
                    if prompt.trim().is_empty() {
                        return Err(crate::builtin::err::input_err(
                            "web_fetch prompt 为空（模型侧参数缺失）",
                        ));
                    }
                    // 租户自上下文 app_name、会话自上下文 session_id（平台身份约定
                    // app_name = tenant_id；收尾小模型三级解析双锚）
                    let tenant_id = _ctx.app_name().to_string();
                    let session_id = _ctx.session_id().to_string();
                    let out = fetcher
                        .fetch(&tenant_id, &session_id, url, prompt)
                        .await
                        .map_err(|e| {
                            // 桥层错误码（webfetch_*）在消息前缀中携带；此处统一
                            // Unavailable 桶——校验类 fail-closed 文案已自解释
                            adk_core::AdkError::new(
                                adk_core::ErrorComponent::Tool,
                                adk_core::ErrorCategory::Unavailable,
                                "tool.web_fetch.failed",
                                e.to_string(),
                            )
                        })?;
                    let redirects: Vec<Value> = out
                        .redirects
                        .iter()
                        .map(|h| json!({ "url": h.url, "status": h.status }))
                        .collect();
                    Ok(json!({
                        "url": out.url,
                        "finalUrl": out.final_url,
                        "status": out.status,
                        "result": governor.govern(&out.result),
                        "cacheHit": out.cache_hit,
                        "redirects": redirects,
                        "truncated": out.truncated,
                    }))
                }
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<WebFetchArgs>(),
    )
}
