//! retry-reflect 反思注入接线（item193 一档采纳）：工具失败 → 结构化反思提示，
//! 模型下一轮自纠重发。上游 `adk-retry-reflect` 3.1.0（crates.io 锁定源码为唯一
//! API 权威）挂在 adk-agent `enhanced-plugins` 管线 `after_tool_call` 钩子上——
//! 本模块只做平台接线三件事：
//!
//! 1. **构造与 kill switch**：[`build_retry_reflect_plugin`] 按配置段构造插件，
//!    `enabled=false` 返回 `None`（两生产装配点跳过注册，行为与未采纳一致）。
//! 2. **拒决感知包装**：上游按英文文案标记识别拒绝类失败；本平台的拒绝类失败有
//!    两种结构化形态，包装层按双判据直接放行（重复必再拒，交框架原生拒绝回执/
//!    审批 reason 回灌既有语义），比文案启发式更准（我方 rule deny 文案
//!    `rejected by rule:` 不在 upstream 标记表内）：
//!    - `Forbidden` 拒绝（[`tools::gating`] `deny_err`：审批 deny 4 码 + 门控拒绝
//!      3 码的包装形态，`is_rejection()=true`）；
//!    - `*.denied` 错误码后缀（server-core `adk_tool_error_code` 的 Unavailable
//!      形态：shell/web_fetch/browser_* 包装器的 rule/operator deny，历史错误码
//!      `tool.shell.denied` 等对外契约不变——category 非拒绝但 code 即拒绝语义）。
//!      两者取并集：`category.is_rejection() || code.ends_with(".denied")`。
//! 3. **与既有重试面的边界（防双重重试）**：
//!    - 模型传输层重试：adk-model client retry（默认开启）——HTTP 面，不经过本钩子；
//!    - 工具重执行预算：框架 `tool_retry_budgets`/`default_retry_budget` 我方装配
//!      从未配置（`max_attempts = 1`），透明重执行不活跃；
//!    - goal run 级重试：goal worker 整轮重跑（goal 域既有），与轮内工具调用层正交。
//!
//!    故反思注入是**轮内模型驱动重试**的唯一入口：不重复执行工具，只改写给模型的
//!    工具结果，重发与否、参数修正由模型决定。插件计数按 invocation 隔离、成功即
//!    清零；backoff 默认 `None`（钩子内零睡眠，多租户 run 不被退避拖住）。
//!
//! 注册点（两条生产装配路径，缺口则反思不生效）：
//! - `builder::build_agent`（attended + subagent 链——native kernel executor 经
//!   agent 装配缓存构建）；
//! - `server-core::TeamRunnerProvider::runner_for`（goal 无人值守链）。
use std::sync::Arc;

use adk_core::async_trait;
use adk_plugin::{AfterToolCallResult, EnhancedPlugin, PluginContext};
use adk_retry_reflect::{RetryReflectPlugin, RetryReflectPluginBuilder};
use config::RetryReflectSection;
use util::{AppError, AppResult};

/// 装配点共享句柄：`enhanced_plugin(...)` 的注册形态。
pub type RetryReflectPluginHandle = Arc<dyn EnhancedPlugin>;

/// 按配置段构造插件句柄：`enabled=false`（kill switch 默认档）返回 `Ok(None)`，
/// 装配点跳过注册；`max_retries=0` 段校验（config validate）先行拦截，此处对
/// 框架 builder 的 `InvalidMaxRetries` 再兜一层映射为 `AppError::Invalid`。
///
/// # Errors
/// 框架 builder 校验失败（当前仅 `max_retries == 0`）时 `AppError::Invalid`。
pub fn build_retry_reflect_plugin(
    section: &RetryReflectSection,
) -> AppResult<Option<RetryReflectPluginHandle>> {
    if !section.enabled {
        return Ok(None);
    }
    let plugin = RetryReflectPluginBuilder::new()
        .max_retries(section.max_retries)
        .build()
        .map_err(|e| AppError::Invalid(format!("[retry_reflect] 插件构造失败：{e}")))?;
    Ok(Some(Arc::new(RefusalAwareRetryReflect(Arc::new(plugin)))))
}

/// 拒决感知包装：上游插件的薄透传层，仅拦截我方结构化拒绝类失败（详见模块文档
/// 第 2 条）。其余失败（MCP/内部/上游/超时等）原样委托——上游内部自带授权文案
/// 标记与非幂等超时跳过、per-invocation 计数与预算耗尽放行。
struct RefusalAwareRetryReflect(Arc<RetryReflectPlugin>);

#[async_trait]
impl EnhancedPlugin for RefusalAwareRetryReflect {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn priority(&self) -> i32 {
        self.0.priority()
    }

    async fn after_tool_call(
        &self,
        tool: Arc<dyn adk_core::Tool>,
        args: &serde_json::Value,
        result: serde_json::Value,
        ctx: Arc<dyn adk_core::CallbackContext>,
        plugin_ctx: &PluginContext,
    ) -> adk_core::Result<AfterToolCallResult> {
        // 结构化拒绝双判据（并集）：① `Forbidden`——tools::gating `deny_err` 形态
        // （审批 deny 4 码 + 门控拒绝 3 码的包装路径，`is_rejection()=true`）；
        // ② `*.denied` 码后缀——server-core `adk_tool_error_code` 形态（shell/
        // web_fetch/browser_* rule/operator deny 产 `Unavailable` 非拒绝类但错误码
        // 即拒绝语义，文案 `rejected by rule:` 亦不在 upstream 标记表）——评审
        // Medium 修复：单靠 ①+文案启发式会漏该形态，拒绝类失败被注入反思制造
        // ≤max_retries 轮无效重试且规则原因泄漏到模型面。注入反思只会制造无效
        // 重试轮；保持框架原生拒绝回执/审批回灌语义不变。
        if let Some(outcome) = ctx.tool_outcome()
            && let Some(error) = &outcome.error
            && (error.category.is_rejection() || error.code.ends_with(".denied"))
        {
            tracing::info!(
                tool_name = %tool.name(),
                error.code = %error.code,
                "retry_reflect.skipped_platform_rejection"
            );
            return Ok(AfterToolCallResult::Continue(result));
        }
        self.0
            .after_tool_call(tool, args, result, ctx, plugin_ctx)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// kill switch 默认档：`enabled=false` 构造返回 None（装配点零注册）。
    #[test]
    fn disabled_section_builds_none() {
        let section = RetryReflectSection::default();
        assert!(!section.enabled, "kill switch 默认关");
        let built = build_retry_reflect_plugin(&section)
            .unwrap_or_else(|e| panic!("默认段构造不应失败：{e}"));
        assert!(built.is_none(), "关闭态不产插件句柄");
    }

    /// 开启态：合法 max_retries 产出句柄；0 档被框架 builder 拒（config validate
    /// 之前的最后防线）。
    #[test]
    fn enabled_section_builds_handle_and_zero_rejected() {
        let ok = build_retry_reflect_plugin(&RetryReflectSection {
            enabled: true,
            max_retries: 2,
        })
        .unwrap_or_else(|e| panic!("合法段构造不应失败：{e}"));
        assert!(ok.is_some(), "开启态产插件句柄");

        let zero = build_retry_reflect_plugin(&RetryReflectSection {
            enabled: true,
            max_retries: 0,
        });
        let Err(zero) = zero else {
            panic!("0 档应被框架 builder 拒绝，实得 Ok");
        };
        assert!(
            matches!(zero, AppError::Invalid(_)),
            "0 档应被拒为 Invalid：{zero}"
        );
    }
}
