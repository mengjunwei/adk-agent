//! `NativeExecutor`（`WorkflowExecutor` 实现）、模型解析与有界 LRU 缓存（M-3 provider/工具指纹）、
//! 恢复上下文判据与跨节点 steer 生产化桥（M-4：超时回收、marker 去重、Returned 转下一条消息）。

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adk_core::{
    Content, DurableRunStore, Part, RunCheckpointRef, RunRecord, RunState, SessionId, SteerOutcome,
    UserId,
};
use adk_server::background::{WorkflowExecutor, WorkflowRunContext, WorkflowState};
use adk_session::SessionService;
use async_trait::async_trait;
use base64::Engine as _;
use dashmap::DashMap;
use futures::StreamExt;
use sea_orm::EntityTrait as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use util::{AppError, AppResult, ErrorEnvelope};
use uuid::Uuid;

use super::fence::{
    AttemptFence, AttemptFenceHook, FencedSessionService, PumpFenceState,
    user_turn_already_persisted, with_session_write_lock,
};
use super::node::{PendingTerminal, enqueue_native_run_inner};
use super::stores::{
    directive_value, format_dispatched_ref, requeue_directive_payload, split_dispatched_ref,
};
use super::workspace_lease::{self, LeaseOutcome, workspace_lease_resource};
use super::{HeldResponseVerdict, NativeKernelConfig, NativeStores, SliceRunStore};
use super::{NATIVE_TARGET, SessionFrameBus};
use crate::builder::{AgentBuildContext, DEFAULT_MAX_ITERATIONS, build_agent};
use crate::deps::AgentDeps;
use crate::deps::{RunInput, TeamTools};
use crate::identity::identity_of;
use crate::translate::{plan, row_lifecycle, sse_of_error};
use transcript::EventKind;

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    hex_lower(Sha256::digest(data).as_slice())
}

/// base_url → 主机段（期C1 出站防线的目的地坐标；无 scheme/解析失败回落原串——
/// 工厂侧容忍粗粒度坐标。手写解析零新依赖：scheme://host[:port]/… 取 host 段）。
fn host_of_base_url(base_url: &str) -> String {
    let after_scheme = base_url.split("://").nth(1).unwrap_or(base_url);
    let host_port = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host = host_port.rsplit_once(':').map_or(host_port, |(h, _)| h);
    // IPv6 裸地址（含多个冒号）不拆端口——整体返回
    if host_port.matches(':').count() > 1 {
        host_port.to_string()
    } else {
        host.to_string()
    }
}

/// 会话事件中仍处于 held（等待确认）状态的全部调用（覆盖所有 author/branch 对——与
/// 框架 `held_tool_calls`/`scan_all_held_calls` 同口径）。供 D-P2-2 残留决定 GC 判定
/// 「该指纹是否仍有挂起调用需要该决定」与 F2 回落回填（approve_sql_backfill 的
/// pending 缺席重建）共用。
pub(crate) fn all_held_calls(events: &[adk_core::Event]) -> Vec<adk_core::HeldToolCall> {
    let mut owners: Vec<(String, String)> = Vec::new();
    for ev in events {
        if ev.actions.tool_confirmation.is_some() {
            let key = (ev.author.clone(), ev.branch.clone());
            if !owners.contains(&key) {
                owners.push(key);
            }
        }
    }
    let mut out = Vec::new();
    for (author, branch) in owners {
        out.extend(adk_core::held_tool_calls(events, &author, &branch));
    }
    out
}

/// provider 配置摘要（M-3）：对 `base_url + api_key + model_key + protocol + context_window + thinking + vision`
/// 做 SHA256——只存/打十六进制摘要，**明文 api_key 绝不写进缓存 key 或日志**。
/// vision 位进摘要（item 186 期A）：建档补标 vision 会换摘要 → 缓存 key 失效重建
///（防线 callback 与视觉工具注册门都随 vision 位变化，缓存不得跨位复用）。
pub fn provider_config_digest(resolved: &llm::ResolvedModel) -> String {
    let mut h = Sha256::new();
    h.update(resolved.base_url.as_bytes());
    h.update(b"\0");
    h.update(resolved.api_key.as_bytes());
    h.update(b"\0");
    h.update(resolved.model_key.as_bytes());
    h.update(b"\0");
    h.update(format!("{:?}", resolved.protocol).as_bytes());
    h.update(b"\0");
    h.update(resolved.context_window.to_le_bytes());
    h.update([u8::from(resolved.thinking.conservative_bool())]);
    h.update([u8::from(resolved.vision.conservative_bool())]);
    sha256_hex(&h.finalize())
}

// ---------------------------------------------------------------------------
// 模型解析抽象（生产走 ModelResolver/ProviderFactory；测试注入脚本假模型，零外部 API）
// ---------------------------------------------------------------------------

pub struct NativeModelSpec {
    pub model: Arc<dyn adk_core::Llm>,
    pub model_id: Uuid,
    pub context_window: u64,
    pub thinking_effort: Option<adk_core::Effort>,
    /// 视觉能力保守投影（item 186 期A）：`ResolvedModel.vision` 三态的布尔面——
    /// 仅建档显式 `Enabled` 为 true。三消费点：① user_content_of 入口硬拒（带图
    /// run 加非视觉模型的组合按 4301 拒绝，堵 D1）；② AgentBuildContext.vision →
    /// before_model_callback 防线（steer/工具生成的漏网图）；③ 视觉依赖工具注册门
    ///（screenshot 等仅 vision 时注入工具集——工具缺席模型自然不调用，比运行期
    /// 拒绝省 token）。
    pub vision: bool,
    /// 视觉出站防线 callback（item 186 期C1 接口反转）：`vision_guard` 工厂按
    /// (model_key, destination_host) 构造——adk-vision ImagePrivacyGuardrail 的
    /// 出站审计/规则门（默认 allow 只记审计）。None = 域关闭/工厂缺席。
    pub pre_model_guard: Option<adk_core::callbacks::BeforeModelCallback>,
    /// provider 配置摘要 hex（由 `provider_config_digest` 生成；非空时进缓存 key）。
    pub provider_digest: String,
}

impl fmt::Debug for NativeModelSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeModelSpec")
            .field("model_id", &self.model_id)
            .field("context_window", &self.context_window)
            .field("thinking_effort", &self.thinking_effort)
            .field("vision", &self.vision)
            .field("pre_model_guard", &self.pre_model_guard.is_some())
            .field("provider_digest", &self.provider_digest)
            .finish()
    }
}

#[async_trait]
pub trait NativeModelProvider: Send + Sync + fmt::Debug {
    async fn resolve_model(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        model_override: Option<Uuid>,
    ) -> AppResult<NativeModelSpec>;
}

pub struct ResolverModelProvider {
    pub resolver: Arc<llm::ModelResolver>,
    pub db: db_core::Database,
    /// 视觉出站防线工厂（item 186 期C1 接口反转，L3 装配注入）：Some 时按
    /// (model_key, destination_host) 构造 adk-vision guardrail callback 进
    /// `NativeModelSpec.pre_model_guard`；None = 域关闭（零回调零依赖）。
    pub vision_guard: Option<Arc<dyn crate::vision::VisionGuardFactory>>,
}

impl fmt::Debug for ResolverModelProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolverModelProvider").finish()
    }
}

#[async_trait]
impl NativeModelProvider for ResolverModelProvider {
    async fn resolve_model(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        model_override: Option<Uuid>,
    ) -> AppResult<NativeModelSpec> {
        let resolved = self
            .resolver
            .resolve(tenant_id, model_override, session_id)
            .await
            .map_err(|e| match e {
                AppError::ModelUnavailable(_) => e,
                other => AppError::ModelUnavailable(other.to_string()),
            })?;
        // `DbModelSource`/`ModelResolver` 本身无内存缓存（每次直查库），故 digest 即时反映换 key/base_url。
        let provider_digest = provider_config_digest(&resolved);
        let thinking_plan =
            crate::thinking::session_thinking_plan_from_db(&self.db, tenant_id, session_id).await;
        let model = llm::ProviderFactory::build_with_thinking_plan(&resolved, thinking_plan)
            .map_err(|_| AppError::ModelUnavailable("模型不可用".into()))?;
        // 期C1：出站防线按 (model_key, destination_host) 构造（工厂自管缓存——
        // 跨 run release 状态由实现方持有）；host 取 base_url 主机段（明文 key
        // 绝不进工厂入参——工厂只认拓扑坐标）。
        let pre_model_guard = match &self.vision_guard {
            Some(factory) => {
                let host = host_of_base_url(&resolved.base_url);
                factory.build_guard(&resolved.model_key, &host)
            }
            None => None,
        };
        Ok(NativeModelSpec {
            model,
            model_id: resolved.model_id,
            context_window: resolved.context_window,
            thinking_effort: thinking_plan.request_effort(),
            vision: resolved.vision.conservative_bool(),
            pre_model_guard,
            provider_digest,
        })
    }
}

// ---------------------------------------------------------------------------
// 输入 JSON 往返（含 base64 附件字节，崩溃恢复不丢附件）
// ---------------------------------------------------------------------------

pub(crate) fn run_input_to_json(input: &RunInput, team_id: Uuid) -> Value {
    let atts: Vec<Value> = input
        .attachments
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "filename": a.filename,
                "mime_type": a.mime_type,
                "bytes_b64": base64::engine::general_purpose::STANDARD.encode(&a.bytes),
            })
        })
        .collect();
    json!({
        "run_id": input.run_id,
        "trace_id": input.trace_id,
        "model_override": input.model_override.map(|u| u.to_string()),
        "thinking": input.thinking,
        "messages": input.messages,
        "team_id": team_id,
        "attachments": atts,
    })
}

pub(crate) fn run_input_from_record(record: &RunRecord) -> Option<RunInput> {
    let mut input = restore_run_input(record)?;
    if let Some(arr) = record.input.get("attachments").and_then(Value::as_array) {
        let mut atts = Vec::new();
        for item in arr {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let filename = item
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let mime_type = item
                .get("mime_type")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream")
                .to_string();
            let bytes = item
                .get("bytes_b64")
                .and_then(Value::as_str)
                .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
                .unwrap_or_default();
            atts.push(attachments::AttachmentInput {
                id,
                filename,
                mime_type,
                bytes,
            });
        }
        input.attachments = atts;
    }
    Some(input)
}

/// durable run 输入 JSON → RunInput 基础复原（P4 前位于 `agent::durable`，随 legacy
/// 镜像面退役迁入本模块；原生 crash 恢复轮消费）：messages 复原（M-P1-5：恢复判据
/// 按入队基线事件数之后的首条非 steer user 行判定，user 行未落时据此补发用户
/// turn）；run_id/trace_id/model_override/thinking 复原——transcript 生命周期行与
/// SSE 终态引用原 run_id。附件字节由 `run_input_from_record` 的 base64 层复原。
fn restore_run_input(record: &RunRecord) -> Option<RunInput> {
    let stored = record.input.as_object()?;
    let messages = stored
        .get("messages")
        .and_then(|v| serde_json::from_value::<Vec<wire::dto::RunMessage>>(v.clone()).ok())
        .unwrap_or_default();
    Some(RunInput {
        run_id: stored.get("run_id")?.as_str()?.to_string(),
        trace_id: stored
            .get("trace_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        messages,
        attachments: Vec::new(),
        model_override: stored
            .get("model_override")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok()),
        thinking: stored
            .get("thinking")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

// ---------------------------------------------------------------------------
// Agent 缓存（有界 LRU + provider/工具定义 schema 指纹）与工具指纹上下文
// ---------------------------------------------------------------------------

struct ToolFingerprintContext {
    user_content: Content,
}

#[async_trait]
impl adk_core::ReadonlyContext for ToolFingerprintContext {
    fn invocation_id(&self) -> &str {
        "tool-fingerprint"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "fingerprint"
    }
    fn app_name(&self) -> &str {
        "fingerprint"
    }
    fn session_id(&self) -> &str {
        "fingerprint"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.user_content
    }
}

async fn toolset_fingerprint(toolset: &Arc<dyn adk_core::Toolset>) -> String {
    let ctx = Arc::new(ToolFingerprintContext {
        user_content: Content::new("user"),
    });
    match toolset.tools(ctx).await {
        Ok(mut tools) => {
            let mut decls: Vec<String> = tools
                .drain(..)
                .map(|t| serde_json::to_string(&t.declaration()).unwrap_or_default())
                .collect();
            decls.sort();
            sha256_hex(decls.join("\n").as_bytes())
        }
        Err(e) => {
            tracing::debug!(error = %e, "工具集枚举失败，指纹退回工具集名");
            sha256_hex(toolset.name().as_bytes())
        }
    }
}

/// 视觉依赖工具名单（item 186 期A 工具注册门）：产出「模型可见图片」的工具仅对
/// 视觉模型注册——非视觉模型下工具缺席，模型自然不调用（比运行期拒绝省一轮
/// token）。浏览器截图类工具不在此列（其 path 输出对非视觉模型仍有用），其结果
/// 的图像注入面（期B B1）由视觉防线 callback 在请求面静默摘除（agent::vision）。
const VISION_DEPENDENT_TOOLS: [&str; 1] = ["screenshot"];

/// 非视觉模型的视觉工具过滤视图：透传内层工具集、按名单剔除视觉依赖工具。
/// `process_llm_request`/`close` 透传内层（工具协议注入与连接生命周期不受过滤影响）；
/// 指纹面（toolset_fingerprint 枚举 tools()）自动反映过滤后名单——缓存 key 随之分化。
/// browser_screenshot 等保留工具的结果图像由防线 callback 摘除（不在工具层装饰——
/// Tool trait 面太宽，装饰器转发面易漂移）。
struct VisionGatedToolset {
    inner: Arc<dyn adk_core::Toolset>,
}

#[async_trait]
impl adk_core::Toolset for VisionGatedToolset {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn tools(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
    ) -> adk_core::Result<Vec<Arc<dyn adk_core::Tool>>> {
        let mut tools = self.inner.tools(ctx).await?;
        tools.retain(|t| !VISION_DEPENDENT_TOOLS.contains(&t.name()));
        Ok(tools)
    }

    async fn process_llm_request(
        &self,
        ctx: Arc<dyn adk_core::ReadonlyContext>,
        request: &mut adk_core::LlmRequest,
    ) -> adk_core::Result<()> {
        self.inner.process_llm_request(ctx, request).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AgentCacheKey {
    tenant_id: Uuid,
    team_id: Uuid,
    model_id: Uuid,
    thinking: String,
    provider_digest: String,
    tools_digest: String,
}

struct AgentCacheEntry {
    agent: Arc<dyn adk_core::Agent>,
    last_used: Instant,
}

// ---------------------------------------------------------------------------
// 附件元数据行（模型可见 fileId 暴露面，单源）
// ---------------------------------------------------------------------------

/// 单附件的模型可见元数据行：`[附件 file {id}: {mime}]`。
///
/// 背景（视觉四工具可用性缺陷的修法 ②）：带图消息的 fileId 只活在 InlineData
/// part 的 uri/annotations 里，而那是 adk 内部元数据、三 provider convert 均
/// 不外发——模型看得见图、看不到 ID，视觉工具（要求显式或可缺省 fileId）无从
/// 引用。本行以 Text part 形态把 ID 放进模型上下文（与 board digest 注入行同
/// 形态先例），agent 可自助引用；视觉工具错误文案与本格式互为指认。
///
/// **单源纪律**：本函数被三处消费——`user_content_of` 注入、`steer_content`
/// 注入、attempt 恢复判据 [`expected_user_text_of`] 构造。恢复判据按持久化
/// user 事件文本与本函数产出做精确相等比对（M-P1-5），任何格式漂移都会让
/// 崩溃恢复窗口重发用户消息——改格式必须三处同步（同文件内强制同源）。
pub(crate) fn attachment_note_line(a: &attachments::AttachmentInput) -> String {
    format!("[附件 file {}: {}]", a.id, a.mime_type)
}

/// 全部附件的元数据行块（多附件 "\n" 连接；无附件为空串）。
pub(crate) fn attachment_note_lines(atts: &[attachments::AttachmentInput]) -> String {
    atts.iter()
        .map(attachment_note_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 一行是否恰为附件元数据标记行（`[附件 file {uuid}: {mime}]`——
/// [`attachment_note_line`] 的产出形态）。严格判定：前缀/后缀整行匹配 + id 段
/// 过 UUID 解析 + mime 段非空——用户正文里同形文本（非整行/非 UUID）不误剥。
///
/// 消费面 = **呈现面剥离**（G3 回放泄漏修复：http-api sessions events DTO 按
/// 此剥 user 行的标记行，机器文本不进用户气泡）。模型可见面（codec 行、框架
/// 历史投影、M-P1-5 恢复判据）**不剥离**——标记行是模型自助引用 fileId 的
/// 唯一文本通道，恢复判据按持久化文本精确比对，剥离会让判据漂移。
pub fn is_attachment_note_line(line: &str) -> bool {
    attachment_note_id_of_line(line).is_some()
}

/// 标记行的严格解析内核（[`is_attachment_note_line`] 与 [`attachment_note_ids`]
/// 单源）：整行恰为 `[附件 file {uuid}: {mime}]` 且 id 可解析为 UUID、mime 非空
/// → `Some(id)`；其余一律 `None`。
fn attachment_note_id_of_line(line: &str) -> Option<Uuid> {
    let inner = line
        .strip_prefix("[附件 file ")
        .and_then(|s| s.strip_suffix(']'))?;
    let (id, mime) = inner.split_once(": ")?;
    if mime.trim().is_empty() {
        return None;
    }
    Uuid::parse_str(id.trim()).ok()
}

/// 从文本中抽出全部附件标记行的附件 id（item 316 G7 B-9；S1 协作臂 Arm C 与 S2
/// 会话附件候选扫描的解析器）：仅**整行恰为** `[附件 file {uuid}: {mime}]` 的行
/// 参与（与 [`is_attachment_note_line`] 同一严格判定内核——单源），按出现顺序
/// 去重返回。用户可自写同形文本 → 本函数只产**候选**，授权恒由 attachments 域
/// `is_readable_by` 逐行判定，候选不构成任何读权。
pub fn attachment_note_ids(text: &str) -> Vec<Uuid> {
    let mut out: Vec<Uuid> = Vec::new();
    for line in text.lines() {
        if let Some(id) = attachment_note_id_of_line(line)
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// 剥离文本中的全部附件元数据标记行（整行精确匹配才剥）。剥离仅用于呈现面
/// （回放 DTO）——语义面（模型上下文/判据）恒保真。
pub fn strip_attachment_note_lines(text: &str) -> String {
    text.lines()
        .filter(|line| !is_attachment_note_line(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// attempt 恢复判据的期望 user 文本（M-P1-5 `user_turn_already_persisted`
/// fallback 分支的 expected 侧构造，单源）：非空消息文本 + 附件元数据行块。
///
/// 形态必须与 codec 落库拼接一致（`session::store::codec::event_to_row` 把全部
/// Text part 以 "\n" 连接进 text 列）：user_content_of 的 text parts 序 = 非空
/// 消息 + 每附件一条元数据行，故 expected = 消息（join ""——多消息场景本就与
/// codec 的 join "\n" 不等，既有取舍不动）+ "\n" + 元数据行块。板摘要等
/// post-注入文本（inject_board_once）不在 expected 内——含板会话在该恢复窗口
/// 本就不相等（既有行为，非本函数引入的回归）。纯图 run（零消息）恒空串——
/// 判据按空 expected 早退 false，行为与改动前一致。
pub(crate) fn expected_user_text_of(input: &RunInput) -> String {
    let msgs = input
        .messages
        .iter()
        .filter(|m| !m.text.trim().is_empty())
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>()
        .join("");
    let notes = attachment_note_lines(&input.attachments);
    if msgs.is_empty() || notes.is_empty() {
        return msgs;
    }
    format!("{msgs}\n{notes}")
}

/// 对归一化产物里的全部 InlineData 注 attachments 锚（item 282 期B B2 图片锚 →
/// item 316 G2 泛化；G2-a）：
/// - `annotations` 对**所有** InlineData 注入 `{fileId, mime, size, digest}`
///   （image 追加 `adkVision {digest, release}` 键——出站防线已放行状态锚，与期C1
///   逐字节等价）；
/// - `uri = adk-attachment://{id}` **仅 image**：非图设 uri 会被 adk-model 的
///   OpenAI 两套 convert 用 `uri` 末段当 PDF 文件名（`attachment.rs::pdf_filename`
///   / `responses_convert.rs`），改变出站文件名且 OpenAI 按文件名推断档型——红线，
///   非图 `uri` 必须保持 None（单测锁定）。
/// - `Part::Text` 无 annotations 载体（文本归一化路径不注锚——生产不进该路径）。
///
/// 锚由 executor 在 `load_attachments` 授权成功后写入 `meta.parts`（用户文本永远
/// 进不了 meta）——G6 放行判据 `meta_anchors_attachment` 只认此形态。
fn apply_attachment_anchor(parts: &mut [Part], a: &attachments::AttachmentInput) {
    let is_image = a.mime_type.to_ascii_lowercase().starts_with("image/");
    let digest_hex = sha256_hex(&a.bytes);
    let anchor = if is_image {
        // ImageRef 锚点（期C1 对齐镜像 ImageRef::to_part 形态）：顶层轻引用
        //（前端 fileId 惰性加载，期B B2）+ adkVision {digest, release} 键
        //（出站防线的已放行状态锚——guardrail 据此免重放行已 release 的图）。
        // digest = 归一化产物的 sha256（归一化重编码后的字节即模型实际收到
        // 的字节，防线按字节判定）。
        serde_json::json!({
            "fileId": a.id.to_string(),
            "mime": a.mime_type,
            "size": a.bytes.len(),
            "digest": digest_hex,
            "adkVision": {
                "digest": format!("sha256:{digest_hex}"),
                "release": serde_json::Value::Null,
            },
        })
    } else {
        // 非图（PDF/ZIP/octet-stream 等）：只注轻引用，无 adkVision 键
        //（guardrail 只处理 image/*，非图锚不进防线）。
        serde_json::json!({
            "fileId": a.id.to_string(),
            "mime": a.mime_type,
            "size": a.bytes.len(),
            "digest": digest_hex,
        })
    };
    for part in parts {
        if let Part::InlineData {
            mime_type,
            uri,
            annotations,
            ..
        } = part
        {
            if mime_type.to_ascii_lowercase().starts_with("image/") {
                *uri = Some(format!("adk-attachment://{}", a.id));
            }
            *annotations = Some(anchor.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// NativeExecutor
// ---------------------------------------------------------------------------

pub struct NativeExecutor {
    pub(crate) config: NativeKernelConfig,
    pub(crate) deps: Arc<AgentDeps>,
    pub(crate) models: Arc<dyn NativeModelProvider>,
    pub(crate) stores: Arc<NativeStores>,
    pub(crate) slice_runs: Arc<SliceRunStore>,
    pub(crate) frames: Arc<dyn SessionFrameBus>,
    pub(crate) outbox: Arc<DashMap<String, PendingTerminal>>,
    /// P2-B2 工作区租约池（cluster 装配且 lease_store 在场才 Some——solo/测试
    /// None 整域跳过，设计 §2.2⑤；attended+subagent 两链共享进程内 refs）。
    pub(crate) workspace_leases: Option<workspace_lease::WorkspaceLeaseManager>,
    agent_cache: Mutex<HashMap<AgentCacheKey, AgentCacheEntry>>,
}

impl fmt::Debug for NativeExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeExecutor")
            .field("queue", &self.config.queue)
            .finish_non_exhaustive()
    }
}

impl NativeExecutor {
    pub fn new(
        config: NativeKernelConfig,
        deps: Arc<AgentDeps>,
        models: Arc<dyn NativeModelProvider>,
        stores: Arc<NativeStores>,
        slice_runs: Arc<SliceRunStore>,
        frames: Arc<dyn SessionFrameBus>,
    ) -> Self {
        slice_runs.set_lease_ttl(config.lease_ttl);
        // P2-B2：cluster 装配（node_identity + lease_store 双在场）才建租约池；
        // 双缺一 = solo/测试形态整域跳过（设计 §2.2⑤ None 直通契约）。
        let workspace_leases = match (&config.node_identity, &deps.lease_store) {
            (Some(node), Some(store)) => Some(workspace_lease::WorkspaceLeaseManager::new(
                Arc::clone(store),
                node.clone(),
                config.workspace_lease_ttl,
                config.workspace_lease_heartbeat,
            )),
            _ => None,
        };
        Self {
            config,
            deps,
            models,
            stores,
            slice_runs,
            frames,
            outbox: Arc::new(DashMap::new()),
            workspace_leases,
            agent_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn run_store(&self) -> Arc<SliceRunStore> {
        Arc::clone(&self.slice_runs)
    }

    /// 清 `LlmAgent` 缓存（供 server-core 接 `bus::publish_toolset_invalidation` /
    /// provider/model 失效通知与测试直调）。
    pub fn clear_agent_cache(&self) {
        let mut g = self
            .agent_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.clear();
    }

    /// 当前缓存中出现过的租户集合（供装配层按需订阅各租户的模型/provider 失效广播）。
    pub fn cached_tenant_ids(&self) -> Vec<Uuid> {
        let g = self
            .agent_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keys()
            .map(|k| k.tenant_id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn agent_cache_len(&self) -> usize {
        let g = self
            .agent_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.len()
    }

    pub(crate) async fn emit_sse(&self, session_id: Uuid, ev: wire::SseEvent) {
        if let Err(e) = self.frames.publish_frame(session_id, ev).await {
            tracing::warn!(session_id = %session_id, error = ?e, "native SSE 帧 bus 发布失败");
        }
    }

    /// 生命周期行持久化：短持会话写锁保护 `MAX(ordinal)`，再经 bus 广播帧。
    pub(crate) async fn append_transcript_locked(
        &self,
        session_id: Uuid,
        row: transcript::NewSessionEvent,
    ) -> AppResult<()> {
        with_session_write_lock(self.deps.lease_store.as_ref(), session_id, || async {
            self.deps.transcript_append(session_id, row).await
        })
        .await
    }

    async fn emit_lifecycle(
        &self,
        session_id: Uuid,
        kind: i16,
        biz_run_id: &str,
        sse: wire::SseEvent,
        text: Option<String>,
    ) {
        if let Err(e) = self
            .append_transcript_locked(session_id, row_lifecycle(kind, biz_run_id, text))
            .await
        {
            tracing::warn!(session_id = %session_id, error = ?e, "native lifecycle 落库失败");
        }
        self.emit_sse(session_id, sse).await;
    }

    fn queue_terminal_for_run(
        &self,
        durable_run_id: &str,
        epoch: u64,
        kind: i16,
        biz_run_id: &str,
        sse: wire::SseEvent,
        text: Option<String>,
    ) {
        self.outbox.insert(
            durable_run_id.to_string(),
            PendingTerminal {
                epoch,
                row: row_lifecycle(kind, biz_run_id, text),
                sse,
            },
        );
    }

    fn queue_early_error(
        &self,
        durable_run_id: &str,
        epoch: u64,
        input: &RunInput,
        err: &AppError,
    ) -> String {
        let mut envelope = ErrorEnvelope::from(err);
        envelope.trace_id = input.trace_id.clone();
        let message = envelope.message.clone();
        self.queue_terminal_for_run(
            durable_run_id,
            epoch,
            EventKind::RUN_ERROR,
            &input.run_id,
            wire::SseEvent::RunError {
                run_id: input.run_id.clone(),
                envelope,
            },
            Some(message.clone()),
        );
        message
    }

    fn fail_directive(message: String, retryable: bool, backoff_ms: Option<u64>) -> Value {
        directive_value(json!({
            "kind": "failed",
            "error": message,
            "retryable": retryable,
            "backoff_ms": backoff_ms,
        }))
    }

    /// High-1：worker 端**只校验、绝不建会话**。生产会话行由 API/入队层保证已存在；
    /// `NotFound` 说明会话已被硬删（或入队与删除竞态），向上返回 `NotFound` 由调用方立即按
    /// `Cancelled` 收口，绝不 `create` 重建同 UUID `sessions` 行、绝不继续跑模型。
    async fn ensure_session(&self, identity: &adk_core::AdkIdentity) -> adk_core::Result<()> {
        let svc: &dyn SessionService = self.deps.sessions.as_ref();
        svc.get_for_identity(identity).await.map(|_| ())
    }

    async fn team_id_for(
        &self,
        record: &RunRecord,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<Uuid> {
        if let Some(t) = record
            .input
            .get("team_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            return Ok(t);
        }
        let row = self
            .deps
            .db
            .tenant_scope(tenant_id)
            .find_by_id::<db_entities::sessions::Entity>(session_id)
            .await
            .map_err(|e| AppError::Database(format!("读取会话 team_id 失败：{e}")))?;
        row.map(|r| r.team_id)
            .ok_or_else(|| AppError::Invalid("会话行不存在，无法解析 team_id".into()))
    }

    async fn cached_agent(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        spec: &NativeModelSpec,
        team_tools: &TeamTools,
        pre_model_guard: Option<adk_core::callbacks::BeforeModelCallback>,
    ) -> AppResult<Arc<dyn adk_core::Agent>> {
        let thinking = spec
            .thinking_effort
            .map(|e| format!("{e:?}"))
            .unwrap_or_default();
        let provider_digest = if spec.provider_digest.is_empty() {
            sha256_hex(spec.model.name().as_bytes())
        } else {
            spec.provider_digest.clone()
        };
        // 视觉工具注册门（item 186 期A）：非视觉模型的工具集包过滤视图——
        // screenshot 等视觉依赖工具缺席；指纹按过滤后名单计算，缓存 key 随视觉位分化
        //（provider_digest 已含 vision 位，双保险）。
        let toolset: Arc<dyn adk_core::Toolset> = if spec.vision {
            Arc::clone(&team_tools.toolset)
        } else {
            Arc::new(VisionGatedToolset {
                inner: Arc::clone(&team_tools.toolset),
            })
        };
        let tools_digest = toolset_fingerprint(&toolset).await;
        let key = AgentCacheKey {
            tenant_id,
            team_id,
            model_id: spec.model_id,
            thinking,
            provider_digest,
            tools_digest,
        };
        {
            let mut cache = self
                .agent_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = cache.get_mut(&key) {
                entry.last_used = Instant::now();
                return Ok(Arc::clone(&entry.agent));
            }
        }
        // instruction 组装见 assemble_base_instruction；max_iterations 引用 builder
        // 单源默认 [`DEFAULT_MAX_ITERATIONS`]（500——旧 8 步硬顶掐死长任务，提上限
        // 后消费方一律引常量防再漂移）；
        // tool_timeout 背板（item229 D2 修复）：必须 ≥ shell 硬上限（600s 单源
        // `SHELL_TIMEOUT_MAX_SECS`）——60s 旧背板会无视调用方 timeout_sec 在上限内
        // 的取值（工具在背板处被提前杀死）。
        let instruction =
            crate::prompts::assemble_base_instruction(self.deps.subagent.get().is_some());
        // 反思注入插件（`[retry_reflect]` 域）：kill switch 关闭态构造 None（不注册）；
        // 开启态每次装配缓存 miss 构造新插件实例——计数按 invocation 隔离，实例间
        // 无共享状态，语义不受多实例影响（构造成本相对 agent 装配可忽略）。
        let retry_reflect =
            crate::retry_reflect::build_retry_reflect_plugin(&self.config.retry_reflect)?;
        let agent_ctx = AgentBuildContext {
            app_name: tenant_id.to_string(),
            agent_name: "root".into(),
            instruction,
            model: spec.model.clone(),
            tools: toolset,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            tool_timeout: Duration::from_secs(tools::builtin::shell::SHELL_TIMEOUT_MAX_SECS),
            intra: Some(crate::compaction::build_intra(10, 3)),
            events_compaction: None,
            context_compaction: None,
            summarizing_history_compactor: None,
            durable_runs: None,
            memory: None,
            thinking_effort: spec.thinking_effort,
            retry_reflect,
            vision: spec.vision,
            pre_model_guard,
        };
        let agent = build_agent(agent_ctx).await?;
        let arc: Arc<dyn adk_core::Agent> = Arc::new(agent);
        let cap = self.config.agent_cache_max_entries.max(1);
        {
            let mut cache = self
                .agent_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while cache.len() >= cap {
                // 简单 LRU：淘汰 last_used 最老的一条（锁内纯内存操作，不跨 await）。
                let oldest_key = cache
                    .iter()
                    .min_by_key(|(_, v)| v.last_used)
                    .map(|(k, _)| k.clone());
                match oldest_key {
                    Some(k) => {
                        cache.remove(&k);
                    }
                    None => break,
                }
            }
            cache.insert(
                key,
                AgentCacheEntry {
                    agent: Arc::clone(&arc),
                    last_used: Instant::now(),
                },
            );
        }
        Ok(arc)
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_runner_for_attempt(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        session_id: Uuid,
        spec: &NativeModelSpec,
        agent: Arc<dyn adk_core::Agent>,
        session_service: Arc<dyn SessionService>,
    ) -> AppResult<adk_runner::Runner> {
        let memory = match self.deps.memory.as_ref() {
            Some(svc) => {
                let mem_project =
                    crate::memory::session_project_id(&self.deps.db, tenant_id, session_id).await;
                let mid = crate::memory::memory_identity(
                    tenant_id,
                    owner_user_id,
                    Some(team_id),
                    mem_project,
                );
                let adapter = adk_memory::MemoryServiceAdapter::new(
                    svc.clone(),
                    mid.app_name.clone(),
                    mid.user_id,
                );
                let adapter = match mid.project_id {
                    Some(pid) => adapter.with_project_id(pid),
                    None => adapter,
                };
                Some(Arc::new(adapter) as Arc<dyn adk_core::Memory>)
            }
            None => None,
        };
        // 不装 PlatformHooks.on_model_error（hooks.rs:95-108 会把非重试 400 改成假 Completed）。
        // record_payloads=true（item178）：工具错误 message 随 warn 日志透出（默认 false
        // 打占位符——生产排障只见错误码不可见真因）；与 builder::build_runner 同口径。
        let base_rc = adk_core::RunConfig {
            record_payloads: true,
            ..adk_core::RunConfig::default()
        };
        let mut b = adk_runner::Runner::builder()
            .app_name(tenant_id.to_string())
            .agent(agent)
            .session_service(session_service)
            .run_config(base_rc)
            .intra_compaction_config(crate::compaction::build_intra(10, 3))
            .context_compaction(crate::compaction::build_context(
                (spec.context_window as usize) * 9 / 10,
                3,
            ))
            .approval_store(self.stores.approvals.clone())
            .action_ledger(self.stores.action_ledger.clone());
        if let Some(mem) = memory {
            b = b.memory_service(mem);
        }
        b.build().map_err(|e| {
            AppError::Internal(format!("原生 Runner 构造失败：{} {}", e.code, e.message))
        })
    }

    /// user turn 装配唯一入口。`vision` 为当前 run 解析模型的视觉能力保守投影：
    /// 带图附件 + 非视觉模型在此**入口硬拒**（item 186 期A D1 门——零网络成本、
    /// 精确可解释，非视觉模型不再直发 provider 吃 400）。
    ///
    /// 错误码归属（既有分段惯例定夺并文档化）：`AppError::ModelUnavailable`（业务
    /// 子段 4301 MODEL_UNAVAILABLE）。定夺依据：run 启动前的模型能力解析失败统一
    /// 归模型域 4301（QA-DEF-P2-14 同款归位——db_source 绑定供应商悬挂/停用均
    /// 走 ModelUnavailable），不走 1001 参数段（附件本身是合法参数，拒绝原因是
    /// 「模型能力不匹配」，与参数格式错误不同类）；文案指路模型选择器换视觉模型
    /// 或移除附件，与 composer 空态引导句式统一。
    async fn user_content_of(&self, input: &RunInput, vision: bool) -> AppResult<Content> {
        // 入口门（D1）：mime 判定与 attachments 入库 sniff 同源（image/* 前缀）——
        // 归一化之前拦截，零解码成本。
        if !vision
            && input
                .attachments
                .iter()
                .any(|a| a.mime_type.to_ascii_lowercase().starts_with("image/"))
        {
            return Err(AppError::ModelUnavailable(
                "当前模型不支持图片输入：请在输入框下方模型选择器中换用视觉模型，或移除图片附件后重试"
                    .into(),
            ));
        }
        let mut parts: Vec<Part> = input
            .messages
            .iter()
            .filter(|m| !m.text.trim().is_empty())
            .map(|m| Part::Text {
                text: m.text.clone(),
            })
            .collect();
        // parity：附件归一化与历史 service.rs 同一入口（legacy 面已退役，此处唯一）。
        // 期B B2 正法注锚 → item 316 G2 泛化：全部 InlineData part 注 attachments 锚
        //（annotations{fileId,mime,size,digest}；image 追加 adkVision 并带
        // adk-attachment://{fileId} uri——非图不设 uri，见 [`apply_attachment_anchor`]）。
        // codec 行 meta.parts 随行落库，前端回放按 fileId 走 /api/files/{id} 惰性
        // 加载（刷新后图片气泡不再丢，B6 消除）。锚面与镜像 ImageRef::to_part 的
        // annotations 形态同构；uri/annotations 为 adk 内部元数据，provider convert
        // 对 image InlineData 均不外发（镜像源码逐型核对），模型可见面零变化。
        for a in &input.attachments {
            let mut norm = self.deps.attachments.normalize(a).await?;
            apply_attachment_anchor(&mut norm, a);
            parts.extend(norm);
            // 附件元数据行（模型可见 fileId 暴露面）：uri/annotations 是 adk 内部
            // 元数据、三 provider convert 不外发（上行注释），模型此前无从得知
            // 附件 ID——视觉四工具（vision_describe/crop/redact/annotate）要求
            // 显式 fileId 时只能瞎猜（QA 三轮实测 blocked）。本行把 ID 以文本
            // 形态放进模型上下文（与 board digest 注入行同形态先例），agent 可
            // 自助引用；格式即视觉工具错误文案指认的「[附件 file …] 标记」。
            // 行文本经 [`attachment_note_line`] 单源——attempt 恢复判据
            //（`expected_user_text_of`）必须同源，否则恢复幂等比对漂移。
            parts.push(Part::Text {
                text: attachment_note_line(a),
            });
        }
        Ok(Content {
            role: "user".into(),
            parts,
        })
    }

    fn steer_bridge(&self) -> SteerBridge {
        SteerBridge {
            deps: self.deps.clone(),
            stores: self.stores.clone(),
            slice_runs: self.slice_runs.clone(),
            config: self.config.clone(),
        }
    }

    /// 供测试直调一轮 steer 处理（正常路径由执行 attempt 的桥接 task 周期调用）。
    /// P3：`epoch` 进领取引用（`durable_run_id:lease_epoch`），崩溃接管后按 epoch 判活回收。
    pub async fn process_steer_items_once(
        &self,
        runner: &adk_runner::Runner,
        identity: &adk_core::AdkIdentity,
        durable_run_id: &str,
        epoch: u64,
    ) {
        self.steer_bridge()
            .tick(runner, identity, durable_run_id, epoch)
            .await;
    }

    /// P2 D-P2-2 残留清理：attempt 收尾后清该会话「已无挂起调用」的框架审批决定行
    /// （`adk_approval_decisions`）。
    ///
    /// inline 确认（`ask_user` / shell·url·action 包装 / `GatedTool` —— 工具内
    /// `hold_or_take_decision`）消费的是业务窄表决定，框架 governed 路径的
    /// `take_approval` 不会被调用 → 框架决定行永久残留，同指纹再次挂起时被
    /// `confirmation_decision_available` / `reconcile_approved_waits` 误当作新决定
    /// （D-P2-2 根因）。判据：会话 events 里仍 held 的调用指纹集合——不在集合内的
    /// 决定行（本轮已消费/已拒/历史残留）经 `take_approval` 删除；仍在集合内的保留
    /// （「分先后批准」/并发批准决定待下一轮 resume 消费）。幂等，失败仅告警（下轮再清）。
    async fn gc_consumed_decisions(&self, tenant_id: Uuid, owner_user_id: Uuid, session_id: Uuid) {
        let Ok(identity) = identity_of(tenant_id, owner_user_id, session_id) else {
            return;
        };
        let events = match self.deps.sessions.get_for_identity(&identity).await {
            Ok(s) => s.events().all(),
            Err(_) => return, // 会话已删/读失败：硬删清场负责，GC 下轮再试
        };
        let held: std::collections::HashSet<String> = all_held_calls(&events)
            .into_iter()
            .map(|h| h.request.fingerprint())
            .collect();
        let app = tenant_id.to_string();
        let user = owner_user_id.to_string();
        let fps = match self
            .stores
            .steer
            .list_session_decision_fingerprints(&app, &user, session_id)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(session_id = %session_id, error = %e, "框架审批决定残留列举失败（下轮 attempt 再清）");
                return;
            }
        };
        if fps.is_empty() {
            return;
        }
        let scope = adk_core::ApprovalScope::new(app, user, session_id.to_string());
        for fp in fps {
            if held.contains(&fp) {
                continue; // 仍有挂起调用需要该决定（待 resume）：保留
            }
            match self.stores.approvals.take_approval(&scope, &fp).await {
                Ok(Some(_)) => tracing::info!(
                    session_id = %session_id,
                    "清除已消费/失效的框架审批决定残留（D-P2-2 GC）"
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    session_id = %session_id,
                    error = %e,
                    "框架审批决定残留清理失败（下轮 attempt 再清）"
                ),
            }
        }
    }

    /// P2-B1 宿主健在阈值（秒）：nodes 表心跳超过本值未更新即判失联（P5 自注册
    /// 面 gone 口径，server-core `cluster/node_sync.rs:30` HEARTBEAT_STALE_AFTER_
    /// SECS 同源——agent 不可依赖 server-core，常量注释互指防漂移）。
    const NODE_HEARTBEAT_STALE_SECS: i64 = 30;

    /// P2-B 回队/重排前的 M-1 pre-wait 取消刷新（评审 F4，park 分支 stores.rs
    /// 同款语义）：heartbeat 刷新租约并读 `cancel_requested`——取消已落库则直接
    /// 取消收口（绝不重排），消除「cancel 与回队竞态 → 一拍延迟收敛」窗口；
    /// 瞬态存储错不阻断重排（wait 自带围栏兜底，残余窗由 finish requeue 分支的
    /// post-wait 复核收口）。
    async fn pre_wait_cancel_refresh(
        &self,
        run_id: &str,
        epoch: u64,
    ) -> Result<Option<Value>, String> {
        match self
            .slice_runs
            .heartbeat(run_id, epoch, self.config.lease_ttl)
            .await
        {
            Ok(true) => Ok(Some(directive_value(json!({ "kind": "cancelled" })))),
            Ok(false) => Ok(None),
            Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                Err("lease lost during pre-wait cancel refresh".into())
            }
            Err(_) => Ok(None),
        }
    }

    /// P2-B1 节点亲和判定与回队执行（claim 后回队形态，设计 §2.1②）。
    ///
    /// 判定链（任一失败/缺席分支 = **本地接管**，护栏「gone 判定失败即本地接管」
    /// ——防宿主死亡时全家互相回队活锁的硬线）：
    /// ① cluster 门：`node_identity` + workspace 钩子双在场（solo/测试整域跳过）；
    /// ② 非审批恢复轮：checkpoint `AwaitingApproval` 不回队（Held 信号契约由 park
    ///    分支独占——见 `waiting_record_is_requeue_form` 判据）；
    /// ③ 宿主登记（`RunWorkspace::workspace_affinity` 只读）：`Local`（本节点有
    ///    worktree，零物化命中）/`Unregistered`（无登记）→ 本地；
    /// ④ 宿主 = 本节点 → 本地执行（**绝不自回队**——互回队活锁负例的第一硬线）；
    /// ⑤ 宿主健在（nodes 表行在场且心跳 ≤[`Self::NODE_HEARTBEAT_STALE_SECS`]
    ///    新鲜；查询失败/宿主非 UUID/行缺失/心跳过期一律本地接管）；
    /// ⑥ 围栏 `wait` 回队（`Running→Waiting`、释放租约、`not_before=now+poll`）——
    ///    下一次 claim 走 claim_step 的 `Waiting→started=0` 分支（durable_
    ///    transitions.rs:49-52）：**不烧 attempt**，与 EXHAUST 判死边界解耦（蓝图
    ///    §9.3）；可认领性一拍后恢复，由宿主或 replica 认领（框架 hand_back_unbuilt
    ///    `worker.rs:1231-1256` 同形先例）。
    async fn affinity_requeue_directive(
        &self,
        record: &RunRecord,
        epoch: u64,
    ) -> Result<Option<Value>, String> {
        let Some(self_node) = self.config.node_identity.as_ref() else {
            return Ok(None);
        };
        let Some(ws) = self.deps.workspace.as_ref() else {
            return Ok(None);
        };
        if matches!(
            record.checkpoint,
            Some(RunCheckpointRef::AwaitingApproval { .. })
        ) {
            return Ok(None);
        }
        let Some(ws_sid) = record.session_id.clone() else {
            return Ok(None);
        };
        // ③ 宿主登记（只读判定——判定路径不建新/不写元数据，防误物化）。
        let host = match ws.workspace_affinity(&ws_sid).await {
            crate::workspace_hook::WorkspaceAffinity::Local
            | crate::workspace_hook::WorkspaceAffinity::Unregistered => return Ok(None),
            crate::workspace_hook::WorkspaceAffinity::Host(h) => h,
        };
        // ④ 宿主=本节点：本地执行。
        if host == *self_node {
            return Ok(None);
        }
        // ⑤ 宿主健在（gone 判定失败即本地接管）。
        if !self.host_node_alive(&host).await {
            tracing::info!(
                session_id = %ws_sid,
                durable_run_id = %record.run_id,
                host = %host,
                "P2-B1 宿主失联/无登记，本地接管继续执行（不回队）"
            );
            return Ok(None);
        }
        // ⑥ 围栏 wait 回队（poll 级空转成本：SQL 两次点写，设计 §2.1 代价口径）。
        // F4：M-1 pre-wait 取消刷新（取消已落库即取消收口，不重排）。
        if let Some(directive) = self.pre_wait_cancel_refresh(&record.run_id, epoch).await? {
            return Ok(Some(directive));
        }
        // DF-1：`not_before` 必须是 `now + poll_interval`（设计 §2.1②「可认领性
        // 一拍后恢复」）——`Some(now)` 会让同一 worker 的 claim 循环（无 idle
        // sleep）立即再认领：非宿主节点面对已登记宿主项目的 run 退化成热循环
        // （实测 3ms 一拍、lease_epoch 7.38s 内飙至 579、单 run 日志 ~579 行）。
        // 与 B2 租约 REQUEUE_BACKOFF 的 `now + backoff` 同形。
        let requeue_after = chrono::Duration::from_std(self.config.poll_interval)
            .unwrap_or_else(|_| chrono::Duration::milliseconds(200));
        match self
            .slice_runs
            .wait(
                &record.run_id,
                epoch,
                Some(chrono::Utc::now() + requeue_after),
            )
            .await
        {
            Ok(()) => {
                tracing::info!(
                    session_id = %ws_sid,
                    durable_run_id = %record.run_id,
                    host = %host,
                    self_node = %self_node,
                    "P2-B1 亲和回队：非宿主节点让位（attempt 不烧，待宿主/replica 一拍后认领）"
                );
                Ok(Some(requeue_directive_payload()))
            }
            Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                Err("lease lost during affinity requeue".into())
            }
            Err(e) => {
                // 瞬态存储错：run 仍在本节点 claim 下（Running 未变）——降级本地执行
                // （判定/动作失败不阻断执行，护栏同款方向）。
                tracing::warn!(
                    run_id = %record.run_id,
                    error = %e,
                    "亲和回队 wait 失败（瞬态），本地接管继续执行"
                );
                Ok(None)
            }
        }
    }

    /// 宿主健在判定：nodes 表行在场且心跳新鲜（state 列只是最后写入态——P5 读取
    /// 口径「活性一律按心跳新鲜度计算」；查询失败/宿主非 UUID/行缺失/心跳过期
    /// 一律 false = 本地接管）。
    async fn host_node_alive(&self, host: &str) -> bool {
        let Ok(host_uuid) = Uuid::parse_str(host) else {
            return false;
        };
        let Ok(row) = db_entities::nodes::Entity::find_by_id(host_uuid)
            .one(self.deps.db.conn())
            .await
        else {
            return false;
        };
        let Some(row) = row else {
            return false;
        };
        // 活性一律按心跳新鲜度算（state 列只是最后写入态，node_sync 读取口径）。
        chrono::Utc::now() - row.last_heartbeat_at
            <= chrono::Duration::seconds(Self::NODE_HEARTBEAT_STALE_SECS)
    }

    /// P2-B2 工作区租约 acquire（设计 §2.2①，**先于** worktree acquire；双租约
    /// 嵌套序：run 租约（框架）→ 工作区租约 → state 锁 → 短锁，单向无反向获取
    /// = 无死锁环，【冲突矩阵】D-5）。solo/测试（租约池 None）直通 `Held(None)`。
    async fn acquire_workspace_lease_step(
        &self,
        session_id: Uuid,
        epoch: u64,
        run_id: &str,
    ) -> Result<WorkspaceLeaseStep, String> {
        let Some(manager) = self.workspace_leases.as_ref() else {
            return Ok(WorkspaceLeaseStep::Held(None));
        };
        let pid = match db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.deps.db.conn())
            .await
        {
            Ok(Some(row)) => row.project_id,
            Ok(None) => {
                return Ok(WorkspaceLeaseStep::Failed(format!(
                    "会话 {session_id} 不存在（工作区租约项目解析失败）"
                )));
            }
            Err(e) => {
                return Ok(WorkspaceLeaseStep::Failed(format!(
                    "工作区租约项目解析失败：{e}"
                )));
            }
        };
        tracing::debug!(
            session_id = %session_id,
            project = %pid,
            resource = %workspace_lease_resource(pid),
            "P2-B2 工作区租约 acquire"
        );
        match manager.acquire(pid).await {
            Ok(LeaseOutcome::Guard(guard)) => Ok(WorkspaceLeaseStep::Held(Some(guard))),
            Ok(LeaseOutcome::Requeue(backoff)) => {
                // §2.2③ 等待上限：他节点持有且持续续租（活跃 run 真在别处执行）——
                // 转回队重排（Waiting 形态不烧 attempt），持有节点 finish 释放后
                // 下一拍认领执行。F4：M-1 pre-wait 取消刷新（取消已落库即取消
                // 收口，不重排）。
                if self.pre_wait_cancel_refresh(run_id, epoch).await?.is_some() {
                    return Ok(WorkspaceLeaseStep::Cancelled);
                }
                match self
                    .slice_runs
                    .wait(
                        run_id,
                        epoch,
                        Some(
                            chrono::Utc::now()
                                + chrono::Duration::from_std(backoff)
                                    .unwrap_or_else(|_| chrono::Duration::seconds(5)),
                        ),
                    )
                    .await
                {
                    Ok(()) => Ok(WorkspaceLeaseStep::Requeue),
                    Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                        Err("lease lost during workspace-lease requeue".into())
                    }
                    Err(e) => Ok(WorkspaceLeaseStep::Failed(format!(
                        "工作区租约回队 wait 失败：{} {}",
                        e.code, e.message
                    ))),
                }
            }
            Err(e) => Ok(WorkspaceLeaseStep::Failed(e.to_string())),
        }
    }

    /// P2-C1 终态检查点上传（设计 §2.3⑦，冲突矩阵集成点 1/2/3——终态序：finish
    /// 七步之后、终态事件写入之前）。zombie 最后一闸：工作区租约已 lost（被接管
    /// 节点抢占）绝不发起上传——指针 CAS 也会拒（旧世代落后），省一次上传与
    /// 废弃对象。返回 `Err(msg)` = 上传失败（调用方分路径：成功路径按 retryable
    /// 重排；取消/终态失败路径降级 warn 不阻断——RPO 退化上一轮检查点）。无租约
    /// 形态（solo/测试整域跳过）与实现方 no-op 直通 `Ok(())`。
    async fn upload_terminal_checkpoint(
        workspace: &std::sync::Arc<dyn crate::workspace_hook::RunWorkspace>,
        lease_guard: Option<&workspace_lease::WorkspaceLeaseGuard>,
        ws_sid: &str,
        run_id: &str,
    ) -> Result<(), String> {
        let Some(guard) = lease_guard else {
            return Ok(());
        };
        if guard.lost() {
            tracing::warn!(
                session_id = %ws_sid,
                durable_run_id = %run_id,
                "工作区租约已 lost（被接管），跳过终态检查点上传（RPO 退化上一轮检查点）"
            );
            return Ok(());
        }
        let lease_epoch = guard.lease_epoch().unwrap_or(0);
        workspace
            .upload_checkpoint(ws_sid, run_id, lease_epoch)
            .await
            .map_err(|e| e.to_string())
    }

    async fn run_attempt(
        &self,
        record: &RunRecord,
        run: WorkflowRunContext,
    ) -> Result<Value, String> {
        let epoch = record.lease_epoch;
        let tenant_id = match Uuid::parse_str(&record.app_name) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Self::fail_directive(
                    format!("app_name 非租户 UUID：{e}"),
                    false,
                    None,
                ));
            }
        };
        let owner_user_id = match Uuid::parse_str(&record.user_id) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Self::fail_directive(
                    format!("user_id 非 UUID：{e}"),
                    false,
                    None,
                ));
            }
        };
        let session_id = match record
            .session_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            Some(v) => v,
            None => {
                return Ok(Self::fail_directive(
                    "session_id 缺失或非 UUID".into(),
                    false,
                    None,
                ));
            }
        };
        let input = match run_input_from_record(record) {
            Some(i) => i,
            None => {
                return Ok(Self::fail_directive(
                    "durable input 无法复原 RunInput".into(),
                    false,
                    None,
                ));
            }
        };
        // DF-4（QA P2-D R2）：attempt 起始直接消费 claim 记录上的 `cancel_requested`
        // （DB 已落库的取消请求）。接管 attempt 的进程内取消令牌全新起步，泵流每
        // ~150ms 才回读一次 DB——预落库取消在快速恢复 run（流 <150ms）必然漏检、
        // 跑完落 Completed 并上传检查点（取消被反转为正常完成）。此处先于一切
        // 副作用（会话准备/亲和回队/工作区租约/物化/恢复重放/模型调用）即走取消
        // 收口：唯一 RunInterrupted 终态经 outbox → on_finish 落库/发帧，与泵流
        // 取消分支同形；本轮未执行即无产出——不做 finish/检查点上传（零物化、
        // 零检查点、零模型调用）。
        if record.cancel_requested {
            tracing::info!(
                session_id = %session_id,
                durable_run_id = %record.run_id,
                attempt = record.attempt,
                "attempt 起始即见 cancel_requested（接管/预落库取消），直接取消收口不执行"
            );
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: "用户取消".to_string(),
                },
                Some("用户取消".to_string()),
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }
        let Some(track) = self.slice_runs.track_for(&record.run_id, epoch) else {
            return Ok(Self::fail_directive(
                "attempt 租约跟踪缺失（fail-closed）".into(),
                false,
                None,
            ));
        };
        let fence = AttemptFence::new(
            self.slice_runs.inner().clone(),
            track,
            record.run_id.clone(),
            epoch,
        )
        .with_session_scope(self.deps.db.clone(), tenant_id, session_id);
        let identity = match identity_of(tenant_id, owner_user_id, session_id) {
            Ok(i) => i,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        let cancel = run.cancel.clone();
        let approval_resume = matches!(
            record.checkpoint,
            Some(RunCheckpointRef::AwaitingApproval { .. })
        );
        let lease_resume = matches!(record.checkpoint, Some(RunCheckpointRef::Session { .. }));
        let resume_invocation_id: Option<String> = match &record.checkpoint {
            Some(RunCheckpointRef::Session { invocation_id, .. })
            | Some(RunCheckpointRef::AwaitingApproval { invocation_id, .. }) => {
                invocation_id.clone()
            }
            _ => None,
        };

        if let Err(e) = self.ensure_session(&identity).await {
            // High-1：会话已被硬删 → 立即以 Cancelled 收口，不写 transcript、不入队错误帧、不重试。
            if e.is_not_found() || e.code == "session.not_found" {
                tracing::info!(
                    session_id = %session_id,
                    durable_run_id = %record.run_id,
                    "会话不存在（已硬删），native attempt 直接 Cancelled 收口（不重建会话）"
                );
                return Ok(directive_value(json!({ "kind": "cancelled" })));
            }
            let retryable = e.is_retryable();
            if !retryable || record.attempt >= record.max_attempts {
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    &input,
                    &AppError::Database(format!("会话准备失败：{} {}", e.code, e.message)),
                );
            }
            return Ok(Self::fail_directive(
                format!("会话准备失败：{} {}", e.code, e.message),
                retryable,
                None,
            ));
        }

        // ── P2-B1 节点亲和（claim 后回队，设计 §2.1②）+ P2-B2 工作区租约（设计
        //    §2.2，先于 worktree acquire——双租约嵌套序 run 租约 → 工作区租约 →
        //    state 锁 → 短锁单向无环）——**评审 F1 修复：判定链前移至 user content
        //    构建之前**。inject_board_once 的 drain_pending 是 at-most-once 消费
        //    （PG consumed_at 落库、无 unconsume）：判定链若在 content 构建之后，
        //    回队 return 即弃已 drain 的通知载荷（board+cluster 部署通知在回队
        //    场景恒失）；前移后回队轮零消费，宿主轮 drain 恰一次送达模型。──
        //    非宿主且宿主健在 → 围栏 wait 回队（attempt 不烧），本节点不再进行
        //    任何装配；宿主=本节点/宿主失联/无登记/判定失败 → None 本地接管继续
        //    （护栏硬线）。guard Drop 承担释放/refs 回扣，lost 经主循环节拍走既有
        //    lease_lost 收口。──
        if let Some(directive) = self.affinity_requeue_directive(record, epoch).await? {
            return Ok(directive);
        }
        let ws_lease_guard = match self
            .acquire_workspace_lease_step(session_id, epoch, &record.run_id)
            .await?
        {
            WorkspaceLeaseStep::Held(guard) => guard,
            WorkspaceLeaseStep::Requeue => return Ok(requeue_directive_payload()),
            WorkspaceLeaseStep::Cancelled => {
                return Ok(directive_value(json!({ "kind": "cancelled" })));
            }
            WorkspaceLeaseStep::Failed(msg) => {
                return Ok(Self::fail_directive(msg, true, None));
            }
        };

        let mut spec = match self
            .models
            .resolve_model(tenant_id, session_id, input.model_override)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                let msg = e.to_string();
                self.queue_early_error(&record.run_id, epoch, &input, &e);
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        // 首 attempt 预压缩（真实窗口与模型已解析——紧邻上方 resolve_model，放其后才合理；
        // 此处覆盖上方占位分支：见下方真正调用块）。
        if record.attempt <= 1 && !lease_resume && !approval_resume {
            if let Err(e) = fence.verify().await {
                return Err(format!("precompact 前租约失效：{} {}", e.code, e.message));
            }
            let report = crate::precompact::precompact_if_needed(
                &self.deps.sessions,
                &identity,
                spec.context_window,
                spec.model.clone(),
            )
            .await;
            if report.compacted {
                tracing::info!(session_id = %session_id, "native run 前预压缩已执行");
            }
        }

        let team_id = match self.team_id_for(record, tenant_id, session_id).await {
            Ok(t) => t,
            Err(e) => {
                let msg = e.to_string();
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        let team_tools = match self.deps.tools.tools_for(team_id, tenant_id).await {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("工具集解析失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        // 出站防线 callback 交 cached_agent（BeforeModelCallback 非 Clone——
        // Box<dyn Fn> 所有权移交；spec 后续只读消费不受影响）
        let pre_model_guard = spec.pre_model_guard.take();
        let agent = match self
            .cached_agent(tenant_id, team_id, &spec, &team_tools, pre_model_guard)
            .await
        {
            Ok(a) => a,
            Err(e) => {
                let msg = format!("LlmAgent 装配失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };
        let fenced_sessions: Arc<dyn SessionService> = Arc::new(FencedSessionService::new(
            self.deps.sessions.clone() as Arc<dyn SessionService>,
            fence.clone(),
            self.deps.lease_store.clone(),
        ));
        let runner = match self
            .build_runner_for_attempt(
                tenant_id,
                team_id,
                owner_user_id,
                session_id,
                &spec,
                agent,
                fenced_sessions,
            )
            .await
        {
            Ok(r) => Arc::new(r),
            Err(e) => {
                let msg = format!("Runner 构造失败：{e}");
                self.queue_early_error(
                    &record.run_id,
                    epoch,
                    &input,
                    &AppError::Internal(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
        };

        let mut run_config = adk_core::RunConfig {
            audit: self.deps.audit.clone(),
            approval_store: Some(self.stores.approvals.clone()),
            action_ledger: Some(self.stores.action_ledger.clone()),
            durable_run_id: Some(record.run_id.clone()),
            deny_on_confirmation_timeout: false,
            tool_confirmation_handler: None,
            // record_payloads=true（item178）：本轮 tool_error warn 日志带真实
            // message（默认 false 只打占位符）；与 builder::build_runner 同口径。
            record_payloads: true,
            invocation_hooks: vec![Arc::new(AttemptFenceHook {
                fence: fence.clone(),
            })],
            ..adk_core::RunConfig::default()
        };
        if let Some(store) = &self.deps.board {
            let identity_b = board::BoardIdentity {
                tenant_id,
                user_id: owner_user_id,
                session_id,
            };
            let mut reg = tools::ToolRegistry::new().with_name("board");
            for t in board::tools::create_board_tools(store.clone(), identity_b) {
                reg.register(t);
            }
            run_config
                .runtime_toolsets
                .push(adk_core::RuntimeToolset::new(Arc::new(reg)));
        }
        crate::service::push_subagent_toolsets(
            &mut run_config,
            self.deps.subagent.get(),
            self.deps.approvals.clone(),
        );

        let sid_str = session_id.to_string();
        let events_before = match self.deps.sessions.get_for_identity(&identity).await {
            Ok(s) => s.events().all(),
            Err(e) => {
                if e.is_not_found() || e.code == "session.not_found" {
                    return Ok(directive_value(json!({ "kind": "cancelled" })));
                }
                return Ok(Self::fail_directive(
                    format!("读取会话历史失败：{} {}", e.code, e.message),
                    e.is_retryable(),
                    None,
                ));
            }
        };

        // M-P1-5：任何恢复/重试 attempt（`attempt > 1`，不再要求 checkpoint 已是 `Session`）
        // 统一做 user 持久化幂等判据，消除「user 行已落库但 `Session` checkpoint 未写即崩溃」窗口重发。
        let attempt_resume = record.attempt > 1 || lease_resume || approval_resume;
        let content = if attempt_resume {
            if (record.attempt > 1 || lease_resume) && !approval_resume {
                match runner
                    .recover_unanswered_calls_with_config(
                        &record.user_id,
                        &sid_str,
                        Some(run_config.clone()),
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                        return Err("lease lost during recover_unanswered_calls".into());
                    }
                    Err(e) => {
                        if matches!(fence.session_exists().await, Ok(false)) {
                            return Ok(directive_value(json!({ "kind": "cancelled" })));
                        }
                        return Ok(Self::fail_directive(
                            format!("recover_unanswered_calls 失败：{} {}", e.code, e.message),
                            e.is_retryable(),
                            None,
                        ));
                    }
                }
            }
            let expected_user_text = expected_user_text_of(&input);
            let base_event_count = record
                .input
                .get("base_event_count")
                .and_then(Value::as_u64)
                .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
                .unwrap_or(0);
            if user_turn_already_persisted(
                &events_before,
                resume_invocation_id.as_deref(),
                &expected_user_text,
                base_event_count,
            ) {
                Content::new("user")
            } else {
                match self.user_content_of(&input, spec.vision).await {
                    Ok(c) => self.inject_board_once(owner_user_id, session_id, &c).await,
                    Err(e) => {
                        self.queue_early_error(&record.run_id, epoch, &input, &e);
                        return Ok(Self::fail_directive(e.to_string(), false, None));
                    }
                }
            }
        } else {
            match self.user_content_of(&input, spec.vision).await {
                Ok(c) => self.inject_board_once(owner_user_id, session_id, &c).await,
                Err(e) => {
                    self.queue_early_error(&record.run_id, epoch, &input, &e);
                    return Ok(Self::fail_directive(e.to_string(), false, None));
                }
            }
        };

        // A4：容量面板七桶分解（run 前请求前测量，整个 run 恒定快照——逐帧随
        // `context_usage` 重复携带同一快照）。legacy `service::measure_breakdown`
        // 同一装配入口（`context_breakdown::measure_for_attempt`），七桶口径单源。
        // fail-open：测量失败/缺席逐桶记 0，绝不影响 run 主流程；线协议字段与格式不变。
        let breakdown = crate::context_breakdown::measure_for_attempt(
            self.deps.as_ref(),
            &identity,
            &content,
            team_tools.as_ref(),
        )
        .await;

        let typed_user = match UserId::try_from(record.user_id.as_str()) {
            Ok(u) => u,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        // item229 P1 worktree 基座：acquire 三态（设计 §2.2，判定与决策同 glue
        // state 锁原子）——run 真正执行前本会话 worktree 就绪（工具面 per-call
        // 根解析可达）；拒绝（同会话在飞且未全取消）=「上一轮尚未结束」不可重试
        // 收口。此前的装配失败退出（abort 面）不触 worktree——「run 未实际执行」
        // 不建副本（设计 §2.4 范围分界）。守卫承担退出释放（Drop——全路径覆盖）。
        // P2-C2 接管物化挂在本调用体内（glue acquire 锁内，设计 §2.4③/冲突矩阵
        // 集成点 4——非 on_claim hook 无失败上报语义）：物化失败（对象存储/git
        // 瞬态错）= retryable 重排（下一 attempt 重试物化，设计 §2.4③ 口径）；
        // 拒并（Conflict）/会话缺失（NotFound）/键非法（Invalid）维持不可重试
        // 收口（既有语义——重试不改变判死结果）。
        let ws_sid = record.session_id.clone().unwrap_or_else(|| sid_str.clone());
        let _ws_guard = match self.deps.workspace.as_ref() {
            Some(ws) => {
                if let Err(e) = ws.acquire(&ws_sid, cancel.clone()).await {
                    let msg = e.to_string();
                    let retryable = matches!(
                        &e,
                        util::AppError::Database(_)
                            | util::AppError::ObjectStore(_)
                            | util::AppError::Internal(_)
                    );
                    let exhausted = record.attempt >= record.max_attempts;
                    if !retryable || exhausted {
                        self.queue_early_error(
                            &record.run_id,
                            epoch,
                            &input,
                            &util::AppError::Conflict(msg.clone()),
                        );
                    }
                    let backoff = retryable.then(|| {
                        adk_core::run_store::RetryBackoff::new(
                            self.config.retry_initial,
                            Duration::from_secs(600),
                        )
                        .delay(record.attempt, None)
                        .as_millis() as u64
                    });
                    return Ok(Self::fail_directive(msg, retryable, backoff));
                }
                Some(WorkspaceReleaseGuard {
                    ws: ws.clone(),
                    sid: ws_sid.clone(),
                })
            }
            None => None,
        };
        let typed_session = match SessionId::try_from(sid_str.as_str()) {
            Ok(s) => s,
            Err(e) => return Ok(Self::fail_directive(e.to_string(), false, None)),
        };
        let invocation = match runner
            .start_with_config(typed_user, typed_session, content, Some(run_config))
            .await
        {
            Ok(inv) => inv,
            Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE => {
                return Err("lease lost at start_with_config".into());
            }
            Err(e) => {
                let retryable = e.is_retryable();
                if !retryable || record.attempt >= record.max_attempts {
                    self.queue_terminal_for_run(
                        &record.run_id,
                        epoch,
                        EventKind::RUN_ERROR,
                        &input.run_id,
                        sse_of_error(&e, &input.run_id, &input.trace_id),
                        Some(e.message.clone()),
                    );
                }
                let backoff = retryable.then(|| {
                    adk_core::run_store::RetryBackoff::new(
                        self.config.retry_initial,
                        Duration::from_secs(600),
                    )
                    .delay(record.attempt, e.retry.retry_after())
                    .as_millis() as u64
                });
                return Ok(Self::fail_directive(
                    format!("{} {}", e.code, e.message),
                    retryable,
                    backoff,
                ));
            }
        };
        let invocation_id = invocation.invocation_id().to_string();
        let interrupt = invocation.interrupt_token();
        let mut events = invocation.into_events();

        if let Err(e) = self
            .slice_runs
            .set_checkpoint(
                &record.run_id,
                epoch,
                RunCheckpointRef::Session {
                    session_id: sid_str.clone(),
                    invocation_id: Some(invocation_id.clone()),
                },
            )
            .await
        {
            return Err(format!("set_checkpoint 失败：{} {}", e.code, e.message));
        }

        self.emit_lifecycle(
            session_id,
            EventKind::RUN_STARTED,
            &input.run_id,
            wire::SseEvent::RunStarted {
                run_id: input.run_id.clone(),
            },
            None,
        )
        .await;

        let bridge_stop = CancellationToken::new();
        // RAII 守卫：run_timeout/租约丢失导致本 future 被外层 drop 时也取消桥接任务（防游离桥抢箱）。
        struct BridgeStopGuard(CancellationToken);
        impl Drop for BridgeStopGuard {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let _bridge_guard = BridgeStopGuard(bridge_stop.clone());
        let bridge_task = {
            let stop = bridge_stop.clone();
            let bridge = self.steer_bridge();
            let bridge_runner = Arc::clone(&runner);
            let bridge_identity = identity.clone();
            let bridge_run_id = record.run_id.clone();
            let bridge_epoch = record.lease_epoch;
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(40)) => {
                            bridge
                                .tick(&bridge_runner, &bridge_identity, &bridge_run_id, bridge_epoch)
                                .await;
                        }
                    }
                }
            })
        };

        let mut deltas = adk_core::EventTextDeltas::default();
        let mut interrupted = false;
        let mut interrupt_sent = false;
        let mut stream_err: Option<adk_core::AdkError> = None;
        // P2 审批挂起：本 attempt 内所有 held 调用（同一轮可能多个）。
        let mut held_requests: Vec<adk_core::ToolConfirmationRequest> = Vec::new();
        let mut final_text = String::new();
        let mut lease_lost = false;
        let mut session_deleted = false;
        let mut fence_cancelled = false;
        let mut tick_count: u32 = 0;

        loop {
            let next = tokio::select! {
                next = events.next() => next,
                _ = cancel.cancelled(), if !interrupt_sent => {
                    interrupt_sent = true;
                    interrupt.cancel();
                    continue;
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    // P2-B2：工作区租约 lost（被接管节点抢占/过期）与 run 租约
                    // fence 失效同一收口路径——共享工作区已被他节点执刀，本 attempt
                    // 停止一切写入。
                    if !fence.is_locally_valid()
                        || ws_lease_guard.as_ref().is_some_and(|g| g.lost())
                    {
                        lease_lost = true;
                        break;
                    }
                    tick_count = tick_count.wrapping_add(1);
                    // High-1 / 快取消：每 ~150ms 核对一次 run cancel_requested 与会话行存活，
                    // 不依赖框架心跳（ttl/3 最长可达 10s）才发现硬删/取消。
                    if tick_count.is_multiple_of(3) {
                        match fence.pump_state().await {
                            PumpFenceState::Continue => {}
                            PumpFenceState::LeaseLost => {
                                lease_lost = true;
                                break;
                            }
                            PumpFenceState::SessionDeleted => {
                                session_deleted = true;
                                interrupt.cancel();
                                break;
                            }
                            PumpFenceState::CancelRequested => {
                                fence_cancelled = true;
                                if !interrupt_sent {
                                    interrupt_sent = true;
                                    interrupt.cancel();
                                }
                            }
                        }
                    }
                    continue;
                }
            };
            let Some(item) = next else { break };
            match item {
                Ok(ev) => {
                    // M-2④：非终态 Ok(ev) 泵流分支同样即时收紧本地 epoch/租约有效性检查。
                    if !fence.is_locally_valid() {
                        lease_lost = true;
                        break;
                    }
                    // P2 真审批挂起：确认事件照常经 `plan` 产出 approval_requested 帧 +
                    // APPROVAL_REQUESTED 行（翻译层既有口径），此处只登记 held 调用，
                    // 流结束后统一写双视图审批面 + park 进 `Waiting(not_before=NULL)`。
                    if let Some(req) = &ev.actions.tool_confirmation {
                        held_requests.push(req.clone());
                    }
                    if ev.llm_response.interrupted {
                        interrupted = true;
                    }
                    if !ev.llm_response.partial
                        && ev.author != "user"
                        && ev.is_final_response()
                        && let Some(content) = &ev.llm_response.content
                    {
                        final_text = content
                            .parts
                            .iter()
                            .filter_map(Part::text)
                            .collect::<Vec<_>>()
                            .join("");
                    }
                    for o in plan(
                        &ev,
                        &input.run_id,
                        &mut deltas,
                        spec.context_window,
                        Some(&breakdown),
                    ) {
                        if let Some(row) = o.row
                            && let Err(e) = self.append_transcript_locked(session_id, row).await
                        {
                            tracing::warn!(session_id = %session_id, error = ?e, "native transcript 落库失败");
                        }
                        if let Some(sse) = o.sse {
                            self.emit_sse(session_id, sse).await;
                        }
                    }
                }
                Err(e) => {
                    stream_err = Some(e);
                    break;
                }
            }
        }
        drop(events);
        bridge_stop.cancel();
        let _ = bridge_task.await;

        if lease_lost
            || !fence.is_locally_valid()
            || stream_err
                .as_ref()
                .is_some_and(|e| e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE)
        {
            return Err("lease lost; attempt dropped without outcome".into());
        }

        // P2 D-P2-2：attempt 收尾清残留框架审批决定（inline 确认消费窄表决定后框架 decision
        // 行无人 take_approval；不清理会在同指纹再次挂起时被误当作新决定）。lease 仍有效
        // 才做（被接管 attempt 不触碰共享审批面）。幂等，失败仅告警。
        self.gc_consumed_decisions(tenant_id, owner_user_id, session_id)
            .await;

        // High-1：运行过程中会话被硬删——立即按 Cancelled 收口，绝不写 Failed/RunError 会话行。
        if session_deleted || !matches!(fence.session_exists().await, Ok(true)) {
            tracing::info!(
                session_id = %session_id,
                durable_run_id = %record.run_id,
                "attempt 收尾前检测到会话已删除，按 Cancelled 收口且不再写会话事件"
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }

        // 取消优先于一切 stream_err/interrupted 分支收口：取消中断流可能以 Err 结束，
        // 只要取消请求已到达就统一按 Cancelled + 唯一 RunInterrupted 收口。
        if cancel.is_cancelled() || fence_cancelled {
            // item229 P1：用户主动停止=走完整收尾（「别再跑了」不是「丢已产出文件」
            // ——设计 §2.4 范围分界），先于终态事件写入
            if let Some(ws) = self.deps.workspace.as_ref() {
                ws.finish(&ws_sid, &record.run_id).await;
                // P2-C1 终态检查点（终态序：finish 后、终态事件写入前）。取消路径
                // 失败降级 warn 不阻断——绝不重排已取消的 run（RPO 退化上一轮）。
                if let Err(e) = Self::upload_terminal_checkpoint(
                    ws,
                    ws_lease_guard.as_ref(),
                    &ws_sid,
                    &record.run_id,
                )
                .await
                {
                    tracing::warn!(
                        session_id = %session_id,
                        durable_run_id = %record.run_id,
                        error = %e,
                        "取消路径终态检查点上传失败（降级 warn，RPO 退化上一轮）"
                    );
                }
            }
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: "用户取消".to_string(),
                },
                Some("用户取消".to_string()),
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }

        // P2 真审批挂起（替换 P1 `confirmation_leak` 运行期防呆）：held 调用登记进
        // 框架 SQL `ApprovalStore` + 业务窄表 `approval_pending`（前端审批卡数据源），
        // 然后 park 进 `Waiting(not_before=NULL)` + `AwaitingApproval` checkpoint
        // （fingerprints 精确）；`on_finish` 发 legacy 同形 Held 挂起帧
        // `RunInterrupted{reason: RUN_HELD_REASON}`，前端据此关流弹卡。
        if !held_requests.is_empty() {
            return self
                .park_for_approval(
                    record,
                    epoch,
                    &input,
                    &invocation_id,
                    session_id,
                    tenant_id,
                    owner_user_id,
                    &held_requests,
                )
                .await;
        }

        if let Some(e) = stream_err {
            let retryable = e.is_retryable();
            let exhausted = record.attempt >= record.max_attempts;
            if !retryable || exhausted {
                // item229 P1：终态失败（不可重试/重试耗尽）先完整收尾再写终态——
                // 已产出文件进分支与共享区；可重试失败不收尾（现场留 worktree，
                // 下次 attempt 复用接着干）
                if let Some(ws) = self.deps.workspace.as_ref() {
                    ws.finish(&ws_sid, &record.run_id).await;
                    // P2-C1 终态检查点（终态序同款）。终态失败路径失败降级 warn
                    // 不阻断——不遮蔽既有终态错（RPO 退化上一轮）。
                    if let Err(e) = Self::upload_terminal_checkpoint(
                        ws,
                        ws_lease_guard.as_ref(),
                        &ws_sid,
                        &record.run_id,
                    )
                    .await
                    {
                        tracing::warn!(
                            session_id = %session_id,
                            durable_run_id = %record.run_id,
                            error = %e,
                            "终态失败路径检查点上传失败（降级 warn，RPO 退化上一轮）"
                        );
                    }
                }
                self.queue_terminal_for_run(
                    &record.run_id,
                    epoch,
                    EventKind::RUN_ERROR,
                    &input.run_id,
                    sse_of_error(&e, &input.run_id, &input.trace_id),
                    Some(e.message.clone()),
                );
            }
            let backoff = retryable.then(|| {
                adk_core::run_store::RetryBackoff::new(
                    self.config.retry_initial,
                    Duration::from_secs(600),
                )
                .delay(record.attempt, e.retry.retry_after())
                .as_millis() as u64
            });
            return Ok(Self::fail_directive(
                format!("{} {}", e.code, e.message),
                retryable,
                backoff,
            ));
        }

        if interrupted {
            // item229 P1：上游中断按停止语义完整收尾（同用户取消），先于终态写入
            if let Some(ws) = self.deps.workspace.as_ref() {
                ws.finish(&ws_sid, &record.run_id).await;
                // P2-C1 终态检查点（终态序同款）。中断路径失败降级 warn 不阻断。
                if let Err(e) = Self::upload_terminal_checkpoint(
                    ws,
                    ws_lease_guard.as_ref(),
                    &ws_sid,
                    &record.run_id,
                )
                .await
                {
                    tracing::warn!(
                        session_id = %session_id,
                        durable_run_id = %record.run_id,
                        error = %e,
                        "中断路径终态检查点上传失败（降级 warn，RPO 退化上一轮）"
                    );
                }
            }
            self.queue_terminal_for_run(
                &record.run_id,
                epoch,
                EventKind::RUN_INTERRUPTED,
                &input.run_id,
                wire::SseEvent::RunInterrupted {
                    run_id: input.run_id.clone(),
                    reason: "上游中断".to_string(),
                },
                Some("上游中断".to_string()),
            );
            return Ok(directive_value(json!({ "kind": "cancelled" })));
        }

        // item229 P1：成功收尾（finish 七步：分支 commit + 变更集回写 + 主线推进）
        // 先于终态事件写入、先于集群 checkpoint 上传（P4 挂点）——checkpoint 才能
        // 捕获回写后的共享区（终态序规格，conflict-matrix 集成点 3）
        if let Some(ws) = self.deps.workspace.as_ref() {
            ws.finish(&ws_sid, &record.run_id).await;
            // P2-C1 终态检查点（设计 §2.3⑦）：finish 后、终态事件写入前。成功
            // 路径上传失败 = retryable 重排（上传重试由下一 attempt 承担——重跑
            // 走 attempt_resume 幂等判据，worktree 复用现场不丢）；指针未写=
            // 安全方向（冲突矩阵 D-1 时序③：attempt 重排与指针无矛盾）。
            if let Err(e) = Self::upload_terminal_checkpoint(
                ws,
                ws_lease_guard.as_ref(),
                &ws_sid,
                &record.run_id,
            )
            .await
            {
                let backoff = adk_core::run_store::RetryBackoff::new(
                    self.config.retry_initial,
                    Duration::from_secs(600),
                )
                .delay(record.attempt, None);
                return Ok(Self::fail_directive(
                    format!("终态检查点上传失败：{e}"),
                    true,
                    Some(backoff.as_millis() as u64),
                ));
            }
        }
        self.queue_terminal_for_run(
            &record.run_id,
            epoch,
            EventKind::RUN_FINISHED,
            &input.run_id,
            wire::SseEvent::RunFinished {
                run_id: input.run_id.clone(),
            },
            None,
        );
        Ok(json!({
            "run_id": input.run_id,
            "durable_run_id": record.run_id,
            "text": final_text,
        }))
    }

    /// P2 审批挂起（park）：held 调用 → 双视图审批面登记 → `park` 指令（外层唯一一次
    /// `finish` 由 `SliceRunStore` 翻译为 `set_checkpoint(AwaitingApproval)` + `wait(None)`）。
    ///
    /// 双视图登记（缺任一都会断链）：
    /// - **框架 SQL `ApprovalStore`**（`adk_approval_pending`，fingerprint 键控）：
    ///   `record_pending` 幂等；`call_id ↔ fingerprint` 映射由 `request` 列携带的
    ///   `function_call_id` 反查（`NativeControlPlane::approve_by_call`），不同工具/
    ///   不同参数指纹天然不同，同批次多调用绝不串卡。
    /// - **业务窄表 `approval_pending`**（`function_call_id` 键控）：前端 `GET
    ///   /api/sessions/{id}/approvals` 卡片列表与 REST 回填寻址的事实源（字段齐：
    ///   callId / requestId / session_id / run_id / tool / preview / created_at）。
    ///
    /// 失败口径：登记失败即不上抛 park（避免「已停靠但无卡片」的死锁）——按
    /// fail-closed 返回失败指令，run 显式 Failed + `RunError`（与 P1 防呆同形收口）。
    #[allow(clippy::too_many_arguments)]
    async fn park_for_approval(
        &self,
        record: &RunRecord,
        epoch: u64,
        input: &RunInput,
        invocation_id: &str,
        session_id: Uuid,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        held: &[adk_core::ToolConfirmationRequest],
    ) -> Result<Value, String> {
        let scope = adk_core::ApprovalScope::new(
            tenant_id.to_string(),
            owner_user_id.to_string(),
            session_id.to_string(),
        );
        let mut fingerprints: Vec<String> = Vec::with_capacity(held.len());
        for req in held {
            let fingerprint = req.fingerprint();
            // ⓪ F2 重挂重置（QA item234 三轮返工 + 定点复审收窄）：停靠时该 call
            //    的 held-key ledger 记录按「可辨虚报」收窄清除——**绝不清除无法
            //    证明为虚报的行**。判别依据 transcript 该 call 的最终 function
            //    响应形态（park 时点响应已持久化，无读取时序窗口）：
            //    - 最终响应=confirmation_pending（held 回执）→ 该重入从未执行，
            //      其 Succeeded 行必为「completion 误记 pending 响应」的虚报 → 清；
            //    - 最终响应=真实执行回执（stdout/exitCode）→ 真执行已持久化，
            //      Succeeded 行 = 真执行终态，**任何时序下不可清除**（非原子窗口
            //      complete→append→park 正常序 append 先于 sweep；append 缺失=
            //      transcript 完整性破坏，超本修复面，随框架演化项登记）；
            //    - 无响应记录（最早窗）→ 无法证明为虚报 → 保守不清（resume
            //      begin 撞记录走重放拒绝=诚实幂等，不虚报成功）。
            let held_key = adk_core::held_call_ledger_key(
                &tenant_id.to_string(),
                &owner_user_id.to_string(),
                &session_id.to_string(),
                req.function_call_id.as_deref().unwrap_or(""),
                &fingerprint,
            );
            {
                // 读取失败（会话缺失/DB 错）按 Unrecorded 保守处理：不清除。
                let verdict = match identity_of(tenant_id, owner_user_id, session_id) {
                    Ok(identity) => match self.deps.sessions.get_for_identity(&identity).await {
                        Ok(session) => super::stores::classify_held_call_response(
                            &session.events().all(),
                            req.function_call_id.as_deref(),
                        ),
                        Err(_) => HeldResponseVerdict::Unrecorded,
                    },
                    Err(_) => HeldResponseVerdict::Unrecorded,
                };
                if matches!(verdict, HeldResponseVerdict::PendingHold) {
                    self.stores.sweep_held_ledger_record(&held_key).await;
                }
            }
            // ① 框架 SQL ApprovalStore（governed 恢复扫描 / take_approval 的事实源）。
            if let Err(e) = self.stores.approvals.record_pending(&scope, req).await {
                let msg = format!(
                    "审批挂起登记失败（框架 approval store）：工具 {} {e}",
                    req.tool_name
                );
                tracing::warn!(session_id = %session_id, error = %e, "park 前登记框架审批 pending 失败");
                self.queue_terminal_for_run(
                    &record.run_id,
                    epoch,
                    EventKind::RUN_ERROR,
                    &input.run_id,
                    sse_of_error(
                        &adk_core::AdkError::new(
                            adk_core::ErrorComponent::Server,
                            adk_core::ErrorCategory::Internal,
                            "native.approval.record_failed",
                            msg.clone(),
                        ),
                        &input.run_id,
                        &input.trace_id,
                    ),
                    Some(msg.clone()),
                );
                return Ok(Self::fail_directive(msg, false, None));
            }
            // ② 业务窄表（前端卡片 + REST 回填寻址）。缺席（未装配审批域）不阻断 park
            // ——卡片列表空但 run 正常停靠，REST 双寻址仍可经 `call_id` 反查 fingerprint 回填。
            if let Some(store) = self.deps.approvals.as_ref() {
                let call_id = req
                    .function_call_id
                    .clone()
                    .unwrap_or_else(|| format!("anon-{fingerprint}"));
                let pending = tools::ApprovalRequest {
                    request_id: Uuid::now_v7(),
                    tenant_id,
                    session_id,
                    owner_user_id,
                    run_id: input.run_id.clone(),
                    function_call_id: call_id.clone(),
                    tool: req.tool_name.clone(),
                    preview: serde_json::to_string(&req.args).unwrap_or_default(),
                    created_at: chrono::Utc::now(),
                };
                if let Err(e) = store.record_pending(pending).await {
                    // 窄表写失败不阻断 park（框架面已在，REST 回填仍可闭环）：留痕。
                    tracing::warn!(
                        session_id = %session_id,
                        call_id = %call_id,
                        error = %e,
                        "审批窄表卡片投影失败（框架面已在，REST 回填仍可闭环）"
                    );
                }
            }
            fingerprints.push(fingerprint);
        }
        tracing::info!(
            session_id = %session_id,
            durable_run_id = %record.run_id,
            held = fingerprints.len(),
            "native 审批挂起：park 进 Waiting 等待用户回填"
        );
        Ok(super::stores::park_directive_payload_with_invocation(
            session_id.to_string(),
            Some(invocation_id.to_string()),
            fingerprints,
        ))
    }

    /// board 首轮注入（parity 对齐 `service.rs:344-361`：digest + drain_pending；仅在真正发送
    /// 用户 turn 的分支调用——首跑或入队后用户行尚未落库的 D0/D1 恢复窗，恢复已有用户行的 attempt 不重 drain）。
    async fn inject_board_once(
        &self,
        owner_user_id: Uuid,
        session_id: Uuid,
        base: &Content,
    ) -> Content {
        let mut user_content = base.clone();
        if let Some(board) = &self.deps.board {
            if let Some(digest) = board.board_digest(owner_user_id, session_id).await {
                user_content.parts.push(Part::Text { text: digest });
            }
            for (_, envelope) in board
                .drain_pending(session_id, board::DRAIN_LIMIT_PER_RUN)
                .await
            {
                user_content.parts.push(Part::Text { text: envelope });
            }
        }
        user_content
    }
}

/// worktree 在飞计数释放守卫（item229 P1 worktree 基座）：attempt 退出恒调
/// release（Drop 承担——覆盖全部退出路径含 panic/取消安全；finish 在守卫存活
/// 期内显式调用，序 = finish → drop(release)，与 cortex ProjectLeaseGuard 同形）。
struct WorkspaceReleaseGuard {
    ws: std::sync::Arc<dyn crate::workspace_hook::RunWorkspace>,
    sid: String,
}

impl Drop for WorkspaceReleaseGuard {
    fn drop(&mut self) {
        self.ws.release(&self.sid);
    }
}

/// P2-B2 工作区租约 acquire 步进结果（`acquire_workspace_lease_step` 产出）。
enum WorkspaceLeaseStep {
    /// 租约在握（None = solo/测试直通——整域跳过）；守卫 Drop 承担释放。
    Held(Option<workspace_lease::WorkspaceLeaseGuard>),
    /// 有界等待超限已转回队重排（wait 围栏写已完成）——run_attempt 返回回队指令。
    Requeue,
    /// F4：pre-wait 取消刷新读到 cancel_requested——返回取消指令（不重排）。
    Cancelled,
    /// store 故障/解析失败：retryable 失败收口（租约未取得不占坑）。
    Failed(String),
}

#[async_trait]
impl WorkflowExecutor for NativeExecutor {
    fn has_workflow(&self, workflow_id: &str) -> bool {
        workflow_id == NATIVE_TARGET
    }

    async fn execute(
        &self,
        workflow_id: &str,
        input: WorkflowState,
        cancel_token: CancellationToken,
    ) -> Result<Value, String> {
        self.execute_durable(
            workflow_id,
            input,
            WorkflowRunContext::detached(Uuid::new_v4().to_string(), cancel_token),
        )
        .await
    }

    async fn execute_durable(
        &self,
        _workflow_id: &str,
        _input: WorkflowState,
        run: WorkflowRunContext,
    ) -> Result<Value, String> {
        let record = match self.slice_runs.inner().get(&run.run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(Self::fail_directive("run 不存在".into(), false, None)),
            Err(e) => return Err(format!("get run 失败：{} {}", e.code, e.message)),
        };
        self.run_attempt(&record, run).await
    }
}

// ---------------------------------------------------------------------------
// 跨节点 steer 生产桥（M-4 + P3 M-P1-4）：epoch 判活回收 + session marker 去重
// + Returned/滞留 pending 转 follow-up（跨链准入锁内入队）
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct SteerBridge {
    pub(crate) deps: Arc<AgentDeps>,
    pub(crate) stores: Arc<NativeStores>,
    pub(crate) slice_runs: Arc<SliceRunStore>,
    pub(crate) config: NativeKernelConfig,
}

/// 领取引用判活（M-P1-4②）：`dispatched_run_id = durable_run_id:lease_epoch`——
/// 该 run 当前行 `state == Running` **且** `lease_epoch` 与记录一致才算活。
/// 崩溃后被新 attempt（epoch+1）接管时旧 dispatched 行**立即视为 stale 可回收**，
/// 不再因「run 仍是 Running」而延迟到 run 结束（旧代码 169s+ 滞留根因）。
/// 旧二进制遗留的裸 run id（无 epoch 后缀）回退旧口径（只看 state）。
async fn dispatched_ref_alive(runs: &SliceRunStore, rec: &str) -> bool {
    let (durable, epoch) = split_dispatched_ref(rec);
    let Ok(Some(r)) = runs.inner().get(durable).await else {
        return false;
    };
    match epoch {
        Some(e) => r.state == RunState::Running && r.lease_epoch == e,
        None => r.state == RunState::Running,
    }
}

impl SteerBridge {
    async fn session_has_marker(&self, identity: &adk_core::AdkIdentity, marker_id: &str) -> bool {
        match self.deps.sessions.get_for_identity(identity).await {
            Ok(s) => s.events().all().iter().any(|e| {
                e.actions
                    .steering
                    .as_ref()
                    .is_some_and(|m| m.steer_id == marker_id)
            }),
            Err(_) => false,
        }
    }

    /// 超期 `dispatched` 回收（P3 M-P1-4①②，活跃桥 tick 与常驻 reconcile 共用）：
    /// - 判活按 epoch（[`dispatched_ref_alive`]）；run 引用 NULL（reconcile 兜底认领的行，
    ///   认领后进程崩溃的残留）一律不活；
    /// - 会话历史已带该 marker（投递成功但状态更新丢失）→ 改 `delivered`，不重投；
    /// - 否则回 `pending`（活跃桥/常驻兜底谁先抢到谁处理，marker 去重 + 幂等键防双投）。
    ///
    /// 返回回收行数。
    pub(crate) async fn reclaim_stale_dispatched(&self) -> usize {
        let cutoff = chrono::Utc::now().timestamp_micros()
            - self
                .config
                .steer_reclaim_after
                .as_micros()
                .min(i64::MAX as u128) as i64;
        let Ok(stale) = self.stores.steer.stale_dispatched(cutoff).await else {
            return 0;
        };
        let mut reclaimed = 0usize;
        for item in stale {
            let alive = match &item.dispatched_run_id {
                Some(rec) => dispatched_ref_alive(&self.slice_runs, rec).await,
                None => false,
            };
            if alive {
                continue;
            }
            if let Some(mid) = &item.marker_steer_id {
                let identity = (|| {
                    let tenant = Uuid::parse_str(&item.app_name).ok()?;
                    let owner = Uuid::parse_str(&item.user_id).ok()?;
                    let session = Uuid::parse_str(&item.session_id).ok()?;
                    crate::identity::identity_of(tenant, owner, session).ok()
                })();
                if let Some(identity) = &identity
                    && self.session_has_marker(identity, mid).await
                {
                    let _ = self
                        .stores
                        .steer
                        .set_status(&item.steer_id, "delivered")
                        .await;
                    continue;
                }
            }
            if self.stores.steer.requeue(&item.steer_id).await.is_ok() {
                reclaimed += 1;
            }
        }
        reclaimed
    }

    /// 常驻兜底（P3 M-P1-4①）：无活跃 native run 的会话，滞留 `pending` steer 转
    /// follow-up run（用户 turn = steer 文本，与 `SteerOutcome::Returned` 同一语义与
    /// 幂等键 `steer-returned:{steer_id}`）。覆盖「run 结束后到达 / 执行节点崩溃后
    /// 无新 attempt 接管」的滞留面——旧代码要等下一次 run 入队才被桥拉走。与活跃
    /// 桥 tick 的互斥：`claim_pending_session` CAS 认领（谁先抢到谁处理）+ 幂等键
    /// 防双建 run。返回转投条数。
    pub(crate) async fn followup_pending_without_active_run(&self) -> usize {
        let Ok(sessions) = self.stores.steer.pending_sessions().await else {
            return 0;
        };
        let mut converted = 0usize;
        for (app, user, sid) in sessions {
            let (Ok(tenant_id), Ok(owner_id), Ok(session_id)) = (
                Uuid::parse_str(&app),
                Uuid::parse_str(&user),
                Uuid::parse_str(&sid),
            ) else {
                continue;
            };
            // 活跃 run 在（Queued/Running/Waiting）：Queued/Running 交给桥内 tick，
            // Waiting（审批停靠）等唤醒后由新 attempt 桥投递——都不在此转投。
            let active = self
                .slice_runs
                .list(
                    adk_core::RunFilter::default()
                        .queue(self.config.queue.clone())
                        .app_name(app.clone())
                        .session_id(sid.clone())
                        .states([RunState::Queued, RunState::Running, RunState::Waiting])
                        .limit(1),
                )
                .await;
            if matches!(active, Ok(v) if !v.is_empty()) {
                continue;
            }
            let Ok(items) = self
                .stores
                .steer
                .claim_pending_session(&app, &user, &sid)
                .await
            else {
                continue;
            };
            for item in items {
                if let Some(mid) = &item.marker_steer_id {
                    let identity = (|| {
                        let tenant = Uuid::parse_str(&app).ok()?;
                        let owner = Uuid::parse_str(&user).ok()?;
                        let session = Uuid::parse_str(&sid).ok()?;
                        crate::identity::identity_of(tenant, owner, session).ok()
                    })();
                    if let Some(identity) = &identity
                        && self.session_has_marker(identity, mid).await
                    {
                        let _ = self
                            .stores
                            .steer
                            .set_status(&item.steer_id, "delivered")
                            .await;
                        continue;
                    }
                }
                let text = item.text.trim().to_string();
                if text.is_empty() && item.attachments.is_empty() {
                    let _ = self
                        .stores
                        .steer
                        .set_status(&item.steer_id, "returned_empty")
                        .await;
                    continue;
                }
                match self
                    .enqueue_followup_run(
                        &item.steer_id,
                        tenant_id,
                        owner_id,
                        session_id,
                        &text,
                        item.attachments.clone(),
                    )
                    .await
                {
                    Ok(()) => converted += 1,
                    Err(e) => {
                        tracing::warn!(
                            steer_id = %item.steer_id,
                            error = %e,
                            "无活跃 run 滞留 pending steer 转 follow-up 失败，回 pending 下轮重试"
                        );
                        let _ = self.stores.steer.requeue(&item.steer_id).await;
                    }
                }
            }
        }
        converted
    }

    async fn tick(
        &self,
        runner: &adk_runner::Runner,
        identity: &adk_core::AdkIdentity,
        current_run_id: &str,
        current_epoch: u64,
    ) {
        // 1) 回收超期 dispatched（epoch 判活——本 attempt 仍持该 epoch 才算活）。
        self.reclaim_stale_dispatched().await;

        // 2) 拉取 pending 并投递本机 Runner::steer（领取引用带 epoch）。
        let Ok(items) = self
            .stores
            .steer
            .take_pending(
                identity.app_name.as_ref(),
                identity.user_id.as_ref(),
                identity.session_id.as_ref(),
                &format_dispatched_ref(current_run_id, current_epoch),
            )
            .await
        else {
            return;
        };
        for item in items {
            if let Some(mid) = &item.marker_steer_id
                && self.session_has_marker(identity, mid).await
            {
                let _ = self
                    .stores
                    .steer
                    .set_status(&item.steer_id, "delivered")
                    .await;
                continue;
            }
            // 期B B3 steer 多模态：文本 + 归一化附件合成投递 Content（非视觉模型的
            // 漏网图由 build_agent 视觉防线 Skip 收口——期A 防线职责面）。
            let content = self.steer_content(&item.text, &item.attachments).await;
            match runner.steer(identity, content).await {
                Ok(receipt) => {
                    let marker_id = receipt.steer_id().to_string();
                    let _ = self
                        .stores
                        .steer
                        .record_marker(&item.steer_id, &marker_id)
                        .await;
                    let bridge = self.clone();
                    let identity_c = identity.clone();
                    let steer_row_id = item.steer_id.clone();
                    let raw_text = item.text.clone();
                    let raw_atts = item.attachments.clone();
                    // 关键：outcome 等待任务绝不随 attempt 桥接 stop 取消——run 结束恰是
                    // SteeringInbox::close() 发出 `SteerOutcome::Returned` 的时刻，若随桥停掉
                    // 会丢掉 Returned 消息；用 60s 有界超时兜底防永久悬挂。
                    tokio::spawn(async move {
                        let out =
                            tokio::time::timeout(Duration::from_secs(60), receipt.outcome()).await;
                        match out {
                            Ok(Ok(SteerOutcome::Delivered { .. })) => {
                                let _ = bridge
                                    .stores
                                    .steer
                                    .set_status(&steer_row_id, "delivered")
                                    .await;
                            }
                            Ok(Ok(SteerOutcome::Returned(content))) => {
                                bridge
                                    .handle_returned(
                                        &steer_row_id,
                                        &identity_c,
                                        &content,
                                        &raw_text,
                                        raw_atts,
                                    )
                                    .await;
                            }
                            Ok(Err(_)) | Err(_) => {
                                if bridge.session_has_marker(&identity_c, &marker_id).await {
                                    let _ = bridge
                                        .stores
                                        .steer
                                        .set_status(&steer_row_id, "delivered")
                                        .await;
                                } else {
                                    let _ = bridge.stores.steer.requeue(&steer_row_id).await;
                                }
                            }
                        }
                    });
                }
                Err(e) if e.code == "agent.steer.no_active_run" => {
                    let content = Content::new("user").with_text(item.text.clone());
                    self.handle_returned(
                        &item.steer_id,
                        identity,
                        &content,
                        &item.text,
                        item.attachments.clone(),
                    )
                    .await;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "steer 投递暂败回 pending");
                    let _ = self.stores.steer.requeue(&item.steer_id).await;
                }
            }
        }
    }

    /// steer 投递 Content 合成（期B B3）：非空文本 → Text part；附件逐个归一化
    /// （与 run 侧 user_content_of 同一 normalizer——降采样/10MB 硬限一致）。纯图
    /// steer（无字）合法。归一化失败（如损坏图）→ 降级投递文本部分并 warn（不丢
    /// steer 主文；附件失败详情进日志）。
    async fn steer_content(&self, text: &str, atts: &[attachments::AttachmentInput]) -> Content {
        let mut content = Content::new("user");
        if !text.trim().is_empty() {
            content = content.with_text(text.to_string());
        }
        for a in atts {
            match self.deps.attachments.normalize(a).await {
                Ok(mut parts) => {
                    // item 316 G2：steer 附件（图与非图）首次获得与 run 同款锚
                    //（单源 [`apply_attachment_anchor`]）——同会话可读者经 G6
                    // `session_ids_of_row`（ANCHOR_SCAN_KINDS 含 STEER）可读。
                    apply_attachment_anchor(&mut parts, a);
                    content.parts.extend(parts);
                    // 附件元数据行（模型可见 fileId 暴露面——与 run 侧
                    // user_content_of 同一单源；steer 事件带 SteeringMarker，
                    // 恢复判据显式跳过 steer 行，无幂等比对耦合）。
                    content.parts.push(Part::Text {
                        text: attachment_note_line(a),
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        attachment_id = %a.id,
                        error = %e,
                        "steer 附件归一化失败，跳过该附件（文本仍投递）"
                    );
                }
            }
        }
        content
    }

    async fn handle_returned(
        &self,
        steer_id: &str,
        identity: &adk_core::AdkIdentity,
        content: &Content,
        fallback_text: &str,
        atts: Vec<attachments::AttachmentInput>,
    ) {
        let text = if content.parts.is_empty() {
            fallback_text.to_string()
        } else {
            content
                .parts
                .iter()
                .filter_map(Part::text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        if text.trim().is_empty() && atts.is_empty() {
            let _ = self
                .stores
                .steer
                .set_status(steer_id, "returned_empty")
                .await;
            return;
        }
        let (Ok(tenant_id), Ok(owner_id), Ok(session_id)) = (
            Uuid::parse_str(identity.app_name.as_ref()),
            Uuid::parse_str(identity.user_id.as_ref()),
            Uuid::parse_str(identity.session_id.as_ref()),
        ) else {
            return;
        };
        match self
            .enqueue_followup_run(steer_id, tenant_id, owner_id, session_id, text.trim(), atts)
            .await
        {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(error = %e, "steer Returned 转下一条消息入队失败，回 pending 重试");
                let _ = self.stores.steer.requeue(steer_id).await;
            }
        }
    }

    /// Returned / 滞留 pending → follow-up run 的统一入队口（P3 M-P1-4③）：
    /// 走与 `POST /run` submit 完全相同的 `session:{id}` 跨链准入锁路径（锁内查
    /// legacy `attended` 非终态 + enqueue），消除与 purge/取消/新 POST 的竞态窗。
    /// 幂等键 `steer-returned:{steer_id}`：多次重试/并发节点同时转投都返回同一
    /// follow-up run（DurableRunStore 唯一索引原子兜底），绝不丢消息也绝不重复开 run。
    async fn enqueue_followup_run(
        &self,
        steer_id: &str,
        tenant_id: Uuid,
        owner_id: Uuid,
        session_id: Uuid,
        text: &str,
        atts: Vec<attachments::AttachmentInput>,
    ) -> AppResult<()> {
        let team_row = self
            .deps
            .db
            .tenant_scope(tenant_id)
            .find_by_id::<db_entities::sessions::Entity>(session_id)
            .await;
        let team_id = match team_row {
            Ok(Some(r)) => r.team_id,
            other => {
                tracing::warn!(session_id = %session_id, ok = other.is_ok(), "steer follow-up 读取会话 team_id 失败");
                return Err(AppError::Invalid("会话行不存在，无法解析 team_id".into()));
            }
        };
        let biz_id = Uuid::now_v7().to_string();
        let input = RunInput {
            run_id: biz_id,
            trace_id: format!("trace-steer-returned-{steer_id}"),
            messages: vec![wire::dto::RunMessage {
                role: "user".into(),
                text: text.to_string(),
            }],
            // 期B B3：steer 附件随 follow-up run 走完整 run 链（入口门/防线/归一化
            // 全部同一口径——崩溃恢复字节已随 durable input base64 复原）。
            attachments: atts,
            model_override: None,
            thinking: false,
        };
        let res = enqueue_native_run_inner(
            &self.deps,
            &self.slice_runs,
            &self.stores.steer,
            &self.config,
            tenant_id,
            team_id,
            owner_id,
            session_id,
            &input,
            adk_core::OnConflict::Enqueue,
            format!("steer-returned:{steer_id}"),
        )
        .await;
        match res {
            Ok(_) => {
                let _ = self
                    .stores
                    .steer
                    .set_status(steer_id, "followup_enqueued")
                    .await;
                Ok(())
            }
            // Conflict（并发键被新 POST 占用 / legacy 互斥 / 锁忙 / 终态收尾 409）：
            // 回 pending 让活跃 run 的桥 tick 经 `Runner::steer` 投递或下轮重试——
            // 绝不在此标记已投递防丢消息。
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// 附件元数据行三方一致性锁（视觉四工具可用性修复的幂等护栏）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod attachment_note_consistency_tests {
    use super::{attachment_note_line, attachment_note_lines, expected_user_text_of};
    use crate::RunInput;
    use adk_core::{Content, Event, Part};
    use uuid::Uuid;

    fn input_of(msgs: &[&str], n_atts: usize) -> RunInput {
        RunInput {
            run_id: "r".into(),
            trace_id: "t".into(),
            messages: msgs
                .iter()
                .map(|t| wire::dto::RunMessage {
                    role: "user".into(),
                    text: (*t).into(),
                })
                .collect(),
            attachments: (0..n_atts)
                .map(|i| attachments::AttachmentInput {
                    id: Uuid::now_v7(),
                    filename: String::new(),
                    mime_type: if i % 2 == 0 {
                        "image/png".to_string()
                    } else {
                        "application/pdf".to_string()
                    },
                    bytes: vec![1, 2, 3],
                })
                .collect(),
            model_override: None,
            thinking: false,
        }
    }

    /// 锁「expected_user_text_of == codec event_to_row 的 text 列拼接」：恢复
    /// 判据 fallback 分支按持久化 user 事件文本精确相等比对（M-P1-5）——注记
    /// 行单源与 codec join "\n" 漂移即重发用户消息。单消息形态（判据主命中面）
    /// 必须精确相等；纯图 run（零消息）expected 恒空（判据早退 false，行为
    /// 与无注记时代一致）；多消息形态沿用既有 join 差异（登记取舍，非本护栏面）。
    #[test]
    fn expected_user_text_matches_codec_text_column_join() {
        // 单消息 + 双附件（图在前文档在后——user_content_of 的 text parts 序）
        let input = input_of(&["看这张图"], 2);
        let expected = expected_user_text_of(&input);
        let notes = attachment_note_lines(&input.attachments);
        assert_eq!(
            expected,
            format!("看这张图\n{notes}"),
            "expected = 消息+元数据行块"
        );
        // codec 拼接模拟：Text parts 序 = 非空消息 + 每附件一条注记行
        let text_parts: Vec<String> = input
            .messages
            .iter()
            .filter(|m| !m.text.trim().is_empty())
            .map(|m| m.text.clone())
            .chain(input.attachments.iter().map(attachment_note_line))
            .collect();
        let mut ev = Event::new("root");
        ev.llm_response.content = Some(Content {
            role: "user".into(),
            parts: text_parts
                .into_iter()
                .map(|text| Part::Text { text })
                .collect(),
        });
        let row = session::store::codec::event_to_row(&ev, "");
        assert_eq!(
            row.text.as_deref(),
            Some(expected.as_str()),
            "codec text 列拼接 == 恢复判据 expected（三方一致性）"
        );
        // fence 侧从事件 parts 取回：row_to_event 把 text 列重组为**单个**
        // Text part（codec.rs 读侧），fence 对 parts join "" 即原串（fence.rs
        // 恢复判据 fallback 比对式）——trim 后与 expected 精确相等
        let persisted = row.text.as_deref().unwrap_or_default();
        assert_eq!(
            persisted.trim(),
            expected.trim(),
            "fence fallback 比对面精确相等"
        );
    }

    #[test]
    fn empty_messages_keep_empty_expected_pure_image_runs() {
        let input = input_of(&[], 1);
        assert!(
            expected_user_text_of(&input).is_empty(),
            "纯图 run expected 恒空——判据空早退语义不变"
        );
    }

    #[test]
    fn no_attachments_keeps_message_only_expected() {
        let input = input_of(&["纯文本"], 0);
        assert_eq!(expected_user_text_of(&input), "纯文本", "无附件形态零变化");
        assert!(attachment_note_lines(&[]).is_empty());
    }

    /// 呈现面剥离严格性锁（G3 回放泄漏修复）：整行精确标记才剥；用户正文同形
    /// 片段（行中/非 UUID/缺 mime 段）不误剥；纯标记行消息剥后为空串。
    #[test]
    fn strip_attachment_note_lines_is_strict() {
        let id = Uuid::now_v7();
        let note = format!("[附件 file {id}: image/png]");
        // 整行标记剥除；正文行保留、行序保持
        let text = format!("看这张图\n{note}\n再帮我看下");
        assert_eq!(
            super::strip_attachment_note_lines(&text),
            "看这张图\n再帮我看下",
            "标记行剥离、正文保留"
        );
        // 纯标记行消息 → 空串（DTO 面转 None）
        assert_eq!(super::strip_attachment_note_lines(&note), "");
        // 正文行中同形片段（非整行）不剥
        let inline = format!("这个 {note} 是刚才那张");
        assert_eq!(
            super::strip_attachment_note_lines(&inline),
            inline,
            "行中片段不误剥"
        );
        // 非 UUID id 段 / 缺 mime 段 / 无闭合 —— 不剥
        assert!(!super::is_attachment_note_line(
            "[附件 file not-a-uuid: image/png]"
        ));
        assert!(!super::is_attachment_note_line(&format!(
            "[附件 file {id}]"
        )));
        assert!(!super::is_attachment_note_line(&format!(
            "[附件 file {id}: image/png"
        )));
        // 判定与注入产出互证：attachment_note_line 产出的行必判真
        let att = attachments::AttachmentInput {
            id,
            filename: String::new(),
            mime_type: "image/png".to_string(),
            bytes: Vec::new(),
        };
        assert!(super::is_attachment_note_line(&attachment_note_line(&att)));
    }
}

#[cfg(test)]
mod g2_anchor_tests {
    use super::{apply_attachment_anchor, attachment_note_ids};
    use adk_core::Part;
    use uuid::Uuid;

    fn att(id: Uuid, mime: &str, bytes: Vec<u8>) -> attachments::AttachmentInput {
        attachments::AttachmentInput {
            id,
            filename: String::new(),
            mime_type: mime.to_string(),
            bytes,
        }
    }

    fn inline(mime: &str) -> Part {
        Part::InlineData {
            mime_type: mime.to_string(),
            data: vec![1, 2, 3],
            uri: None,
            annotations: None,
        }
    }

    /// 图片锚：uri=adk-attachment://{id} + annotations{fileId,mime,size,digest,adkVision}
    /// ——与期B/期C1 既有形态逐键等价（不回归）。
    #[test]
    fn image_anchor_keeps_uri_and_adkvision() {
        let id = Uuid::now_v7();
        let a = att(id, "image/png", vec![1, 2, 3, 4]);
        let mut parts = vec![inline("image/png")];
        apply_attachment_anchor(&mut parts, &a);
        match &parts[0] {
            Part::InlineData {
                uri, annotations, ..
            } => {
                assert_eq!(
                    uri.as_deref(),
                    Some(format!("adk-attachment://{id}").as_str()),
                    "image 保留 uri 锚"
                );
                let ann = annotations.as_ref().unwrap_or_else(|| panic!("应注锚"));
                assert_eq!(ann["fileId"], id.to_string());
                assert_eq!(ann["mime"], "image/png");
                assert_eq!(ann["size"], 4);
                let digest = ann["digest"].as_str().unwrap_or_default();
                assert_eq!(digest.len(), 64, "digest 为 sha256 hex");
                let av = ann
                    .get("adkVision")
                    .unwrap_or_else(|| panic!("image 须带 adkVision 键：{ann}"));
                assert_eq!(av["digest"], format!("sha256:{digest}"));
                assert!(av["release"].is_null());
            }
            other => panic!("应为 InlineData：{other:?}"),
        }
    }

    /// 非图锚（G2 红线）：annotations 齐全、无 adkVision 键、**uri == None**
    /// （uri 会改变 OpenAI convert 的 PDF 文件名）。覆盖生产 sniff 全值域三种非图 mime。
    #[test]
    fn non_image_anchor_sets_annotations_without_uri_or_adkvision() {
        for mime in [
            "application/pdf",
            "application/zip",
            "application/octet-stream",
        ] {
            let id = Uuid::now_v7();
            let a = att(id, mime, vec![9, 9, 9]);
            let mut parts = vec![inline(mime)];
            apply_attachment_anchor(&mut parts, &a);
            match &parts[0] {
                Part::InlineData {
                    uri, annotations, ..
                } => {
                    assert!(
                        uri.is_none(),
                        "非图红线：不得设 uri（OpenAI PDF 文件名取 uri 末段）：{mime} -> {uri:?}"
                    );
                    let ann = annotations
                        .as_ref()
                        .unwrap_or_else(|| panic!("应注锚：{mime}"));
                    assert_eq!(ann["fileId"], id.to_string());
                    assert_eq!(ann["mime"], mime);
                    assert_eq!(ann["size"], 3);
                    assert_eq!(ann["digest"].as_str().unwrap_or_default().len(), 64);
                    assert!(
                        ann.get("adkVision").is_none(),
                        "非图不得带 adkVision 键（guardrail 仅 image/*）：{ann}"
                    );
                }
                other => panic!("应为 InlineData：{other:?}"),
            }
        }
    }

    /// 混合 parts：只注 InlineData，Text part 原样不动；多个 InlineData 同注同锚。
    #[test]
    fn anchor_only_touches_inline_data_parts() {
        let id = Uuid::now_v7();
        let a = att(id, "application/pdf", vec![7]);
        let mut parts = vec![
            Part::Text {
                text: "正文".into(),
            },
            inline("application/pdf"),
            Part::Text {
                text: "[附件 file x: application/pdf]".into(),
            },
            inline("application/pdf"),
        ];
        apply_attachment_anchor(&mut parts, &a);
        assert!(matches!(&parts[0], Part::Text { text } if text == "正文"));
        assert!(matches!(&parts[2], Part::Text { text } if text.starts_with("[附件 file")));
        for idx in [1, 3] {
            match &parts[idx] {
                Part::InlineData {
                    uri, annotations, ..
                } => {
                    assert!(uri.is_none());
                    assert_eq!(
                        annotations.as_ref().map(|a| &a["fileId"]),
                        Some(&serde_json::json!(id.to_string()))
                    );
                }
                other => panic!("parts[{idx}] 应为 InlineData：{other:?}"),
            }
        }
    }

    /// B-9 `attachment_note_ids`：严格整行解析（与 is_attachment_note_line 单源）、
    /// 多行按序、重复去重；非 UUID/行内片段/缺 mime/无闭合一律不命中。
    #[test]
    fn attachment_note_ids_strict_parsing_and_dedup() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let text = format!(
            "看这张\n[附件 file {a}: image/png]\n一行里 [附件 file {b}: image/png] 不算\n[附件 file {b}: application/pdf]\n[附件 file {a}: image/png]\n[附件 file not-a-uuid: image/png]\n[附件 file {b}: ]\n[附件 file {b}: image/png"
        );
        assert_eq!(
            attachment_note_ids(&text),
            vec![a, b],
            "仅整行合法标记命中，按出现序去重"
        );
        assert!(attachment_note_ids("无标记文本").is_empty());
        // 与 is_attachment_note_line 单源一致性
        let note = format!("[附件 file {a}: image/png]");
        assert_eq!(attachment_note_ids(&note), vec![a]);
        assert!(super::is_attachment_note_line(&note));
    }
}
