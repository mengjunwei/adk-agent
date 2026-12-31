//! 视觉工具集（item 186 期C2，feature `vision`）：vision_describe / vision_crop /
//! vision_redact / vision_annotate 四工具——图像问答与确定性编辑与主对话解耦。
//!
//! fileId 寻址（视觉四工具可用性修复，QA 三轮实测「贴图后 agent 拿不到 ID 被
//! 格式校验拒 → blocked」；句柄形态对齐上游 native 用法——adk-vision
//! toolset/mod.rs resolve 的「digest ∨ 会话 artifact 名」双形态与「前序工具
//! 结果/上下文文本暴露句柄」暴露形态，对照结论见交付报告）：
//! - **显式直用（兼容面）**：fileId = 附件 UUID，来源 = 带图消息的模型可见
//!   元数据行 `[附件 file {id}: {mime}]`（agent executor.rs 注入——uri/
//!   annotations 是 adk 内部元数据、provider 不外发，模型此前无从得知 ID），
//!   或编辑工具响应 JSON 的 fileId（链式处理）。
//! - **digest 句柄（native 对齐）**：`sha256:{64hex}` 直用——编辑工具结果
//!   JSON 恒携带 digest（store_edited），模型链式处理可直接引用（native 用法
//!   同款：前序工具返回的 digest 即合法句柄）；按租户+digest 定位附件行。
//! - **缺省引用（新增面）**：fileId 省略/空 → [`latest_session_image_id`]
//!   取会话最近一张图（codec 行锚主源 + 会话绑定附件行兜底，双源择序理由见
//!   该函数文档）——「看这张图/裁一下刚发的图」零 ID 直用。上游 native 的
//!   image 参数恒必填、无缺省对应物——本面为自研增件（贴图主流程形态差，有据）。
//! - 校验失败文案带教学指认（格式来源 + 缺省用法），模型可自纠重发。
//!
//! 装配（镜像三件套的 V1 对应面）：
//! - 描述后端 = **会话当前视觉模型**（调用期经 ModelResolver 解析会话模型，
//!   vision 建档才服务）——LlmDescriber remote 面（cloud feature），走 governed
//!   path：VisionRuntime + 共享出站门（默认 allow 规则，与 guardrail 同款——
//!   放行/拒收策略与审计由 EgressGate 一处裁决）。
//! - 确定性编辑（crop/redact/annotate）= adk-vision `DeterministicEditor`
//!   （零模型纯像素）经 VisionRuntime 本地 editor 路由——编辑产物经 MediaStore
//!   （我方 AdkArtifactAdapter 桥——附件即产物存储）artifact 化后重入库为
//!   新附件（UploadAck.fileId——前端产物卡/回放直接消费）。
//! - 权限：附件字节读取走与 run/steer 同一属主判定（工具上下文 user_id =
//!   run 属主——owner 自跑读自身附件；协作者代操作经会话属主身份语义覆盖）。
//!
//! 零本地推理（owner 2026-12-28）：描述后端恒远程 provider；编辑为纯像素操作
//! （DeterministicEditor 无模型）。审批带图证据面（approval_evidence）登记后续演进。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use adk_vision::{
    BBox, DecodeLimits, DescribeSpec, EditOp, EgressGate, LlmDescriber, MediaScope, MediaStore,
    Overlay, Rgba, SourceImage, VisionCx, VisionRuntime,
};
use serde_json::{Value, json};
use uuid::Uuid;

use attachments::artifact::ArtifactService;

/// 编辑工具产物 PNG 编码上限（与 screenshot inline 预算同档；确定性编辑产物
/// 通常小于源图——超限拒绝并指路缩小裁剪/区域）。
const EDIT_OUTPUT_BUDGET_BYTES: usize = 4 * 1024 * 1024;

/// 视觉工具集装配依赖（server-core vision feature 装配段构造；pub 面 = 集成
/// 测试同款装配——域装配外的 run 级 E2E 需要真工具注册，字段保持 crate 内）。
pub struct VisionToolDeps {
    /// 附件字节读取与产物重入库（run/steer 同一 ArtifactService 实例）。
    pub(crate) artifacts: Arc<ArtifactService>,
    /// 框架产物 trait 桥（MediaStore 的 artifact 后端——编辑产物 artifact 化）。
    pub(crate) adk_artifacts: Arc<dyn adk_artifact::ArtifactService>,
    /// 出站门（描述工具出站图经此放行——默认 allow_private_networks 只记内存
    /// receipt；与 guardrail 工厂 gate 同规则不同实例，统一收口登记后续演进）。
    pub(crate) gate: Arc<EgressGate>,
    /// 会话模型解析（描述后端 = 会话当前模型，vision 建档才服务）。
    pub(crate) resolver: Arc<llm::ModelResolver>,
    /// 会话事件/附件行查询（缺省 fileId 解析——codec 行锚主源 + 会话绑定附件
    /// 行兜底，见 [`latest_session_image_id`]）。
    pub(crate) db: db_core::Database,
    /// 会话根解析器（item 282 B-1）：编辑产物落会话 worktree 的
    /// `.tool-results/{session_id}/` 相对副本——装配点注入 workspace glue；
    /// None/未解析 = 旁路（不写工作区副本、响应省略 `path`，既有行为不变）。
    pub(crate) root_resolver: Option<Arc<dyn tools::SessionRootResolver>>,
}

impl VisionToolDeps {
    /// 装配构造（默认 allow 规则出站门——C1 定稿同款，收紧规则由配置面演进）。
    pub fn new(
        artifacts: Arc<ArtifactService>,
        resolver: Arc<llm::ModelResolver>,
        db: db_core::Database,
    ) -> Self {
        let gate = Arc::new(EgressGate::new(
            adk_core::egress::EgressPolicy::allow_private_networks(),
            adk_vision::EgressConfig::default(),
            Arc::new(adk_vision::InMemoryEgressRecorder::new()),
        ));
        let adk_artifacts: Arc<dyn adk_artifact::ArtifactService> =
            Arc::new(attachments::artifact::adk_adapter::AdkArtifactAdapter::new(
                Arc::clone(&artifacts),
                db.clone(),
            ));
        Self {
            artifacts,
            adk_artifacts,
            gate,
            resolver,
            db,
            root_resolver: None,
        }
    }

    /// 注入会话根解析器（item 282 B-1）：编辑产物成功后同步落会话 worktree
    /// `.tool-results/{session_id}/` 副本并在响应给相对 `path`（沙盒可读、无凭证
    /// 约束）。装配点 server-core 传 workspace glue；直构测试可省略（None）。
    pub fn with_root_resolver(mut self, resolver: Arc<dyn tools::SessionRootResolver>) -> Self {
        self.root_resolver = Some(resolver);
        self
    }
}

/// base_url → 主机段（与 agent 侧 host_of_base_url 同口径；server-core 本地副本
/// 避免跨 crate 泄漏内部 helper）。
fn host_of(base_url: &str) -> String {
    let after_scheme = base_url.split("://").nth(1).unwrap_or(base_url);
    let host_port = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host = host_port.rsplit_once(':').map_or(host_port, |(h, _)| h);
    if host_port.matches(':').count() > 1 {
        host_port.to_string()
    } else {
        host.to_string()
    }
}

fn adk_tool_error(code: &'static str, message: String) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::InvalidInput,
        code,
        message,
    )
}

/// 工具上下文 → (tenant, user, session) 三元组（附件寻址与 VisionCx 媒体作用域）。
fn ids_of(ctx: &Arc<dyn ToolContext>) -> (Uuid, Uuid, Uuid) {
    let tenant = Uuid::parse_str(ctx.app_name()).unwrap_or_else(|_| Uuid::nil());
    let user = Uuid::parse_str(ctx.user_id()).unwrap_or_else(|_| Uuid::nil());
    let session = Uuid::parse_str(ctx.session_id()).unwrap_or_else(|_| Uuid::nil());
    (tenant, user, session)
}

/// 媒体作用域 cx（app/user/session —— MediaStore artifact 归属与编辑存储定位）。
fn vision_cx(ctx: &Arc<dyn ToolContext>) -> VisionCx {
    let (tenant, user, session) = ids_of(ctx);
    VisionCx::current().with_media_scope(MediaScope::new(
        tenant.to_string(),
        user.to_string(),
        session.to_string(),
    ))
}

/// 会话视觉模型解析（vision 建档才服务；非视觉会话 → 工具错误指路换视觉模型
/// ——与入口门文案同语义。零本地推理：恒远程 provider）。
async fn describer_llm(
    deps: &VisionToolDeps,
    ctx: &Arc<dyn ToolContext>,
) -> adk_core::Result<(Arc<dyn adk_core::Llm>, String)> {
    let (tenant, _user, session) = ids_of(ctx);
    let resolved = deps
        .resolver
        .resolve(tenant, None, session)
        .await
        .map_err(|e| adk_tool_error("tool.vision.model_unavailable", e.to_string()))?;
    if !resolved.vision.conservative_bool() {
        return Err(adk_tool_error(
            "tool.vision.model_unavailable",
            "当前模型不支持图片输入：请换用视觉模型后再调用视觉工具".into(),
        ));
    }
    let host = host_of(&resolved.base_url);
    let llm = llm::ProviderFactory::build(&resolved)
        .map_err(|e| adk_tool_error("tool.vision.model_unavailable", e.to_string()))?;
    Ok((llm, host))
}

/// 描述/编辑共用运行时（每调用构建——构造轻量：builder + 路由注册；跨调用
/// 状态只有出站门 receipt 与 MediaStore，二者按依赖注入持久）。
fn runtime_for(
    deps: &VisionToolDeps,
    llm: Option<(Arc<dyn adk_core::Llm>, String)>,
) -> adk_core::Result<VisionRuntime> {
    let mut b = VisionRuntime::builder()
        .editor(Arc::new(adk_vision::DeterministicEditor::new()))
        .shared_egress_gate(Arc::clone(&deps.gate))
        .media_store(MediaStore::new(Arc::clone(&deps.adk_artifacts)));
    if let Some((llm, host)) = llm {
        let describer = LlmDescriber::remote_with_hosts(llm, [host])
            .map_err(|e| adk_tool_error("tool.vision.describer_failed", e.to_string()))?;
        b = b.remote_describer(Arc::new(describer));
    }
    b.build()
        .map_err(|e| adk_tool_error("tool.vision.runtime_failed", e.to_string()))
}

/// 缺省 fileId 回扫窗口（session_events 倒序扫描上限——单会话行 meta 全量
/// 解析成本有界；窗口外旧锚由显式 fileId 兜底，模型上下文里 ID 恒在场）。
const LATEST_IMAGE_SCAN_ROWS: u64 = 400;

/// 会话最近一张图片附件（缺省 fileId 解析单源，修法 ①）。
///
/// 双源择序（按仓库实现现实写明）：
/// 1. **主源 = session_events codec 行锚**：user_content_of 给带图 user 轮的
///    meta.parts InlineData 注 `{fileId,…}` 锚（agent executor.rs，期B B2 正法）。
///    贴图/上传主流程的 attachments 行 session_id **恒 NULL**（uploads 路由
///    `store(…, None, …)`——上传先于会话语境，行落库后无回填），attachments 表
///    按会话查询对贴图不可见——对话内贴图（owner 缺陷主流程）唯一可靠来源是
///    本锚。倒序扫窗内首个人选即「最近一张」（ordinal 单调）。
/// 2. **兜底源 = attachments 表会话绑定行**（session_id 非空 + kind=1 图类，
///    created_at 倒序取一）：视觉工具产物（store_edited 绑会话）与工作区产物
///    抄送（capture_workspace_file 绑会话）落这里——它们不产生 codec 行锚。
///    仅主源零命中才回退，避免「刚贴图却引用到更早的工具产物」反直觉（工具
///    产物的 fileId 已在工具响应文本中，模型本可显式引用）。
///
/// 查询与 transcript 同款直查（session_events 无租户列、附件行用户全局寻址，
/// 均无 TenantScope 面）；解析失败/业务行（meta 非 RowMeta 形态）静默跳过。
/// DB 故障走 Err（不静默降 None——「没有图」与「查不了」对模型是两种可纠行）。
async fn latest_session_image_id(
    db: &db_core::Database,
    session_id: Uuid,
) -> util::AppResult<Option<Uuid>> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
    // 主源：codec 行锚（MESSAGE + USER 行才承载用户图锚；工具结果图不注锚）
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session_id))
        .filter(db_entities::session_events::Column::Kind.eq(transcript::EventKind::MESSAGE))
        .filter(db_entities::session_events::Column::Role.eq(transcript::EventRole::USER))
        .order_by_desc(db_entities::session_events::Column::Ordinal)
        .limit(LATEST_IMAGE_SCAN_ROWS)
        .all(db.read_conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))?;
    for row in rows {
        let Some(meta) = row.meta else { continue };
        let Ok(m) = serde_json::from_value::<session::store::codec::RowMeta>(meta) else {
            continue;
        };
        for part in &m.parts {
            if let adk_core::Part::InlineData {
                mime_type,
                annotations,
                ..
            } = part
            {
                if !mime_type.starts_with("image/") {
                    continue;
                }
                if let Some(id) = annotations
                    .as_ref()
                    .and_then(|a| a.get("fileId"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    return Ok(Some(id));
                }
            }
        }
    }
    // 兜底：会话绑定图类附件行（工具产物/工作区抄送）
    let row = db_entities::attachments::Entity::find()
        .filter(db_entities::attachments::Column::SessionId.eq(session_id))
        .filter(db_entities::attachments::Column::Kind.eq(1_i16))
        .order_by_desc(db_entities::attachments::Column::CreatedAt)
        .one(db.read_conn())
        .await
        .map_err(|e| util::AppError::Database(e.to_string()))?;
    Ok(row.map(|r| r.id))
}

/// 工具入参 fileId 解析（修法 ①③ 合一面）：显式值直用（兼容原语义，非法
/// UUID 给出教学文案——指认 [附件 file …] 标记来源）；缺省回会话最近一张图。
async fn resolve_file_id(
    deps: &VisionToolDeps,
    ctx: &Arc<dyn ToolContext>,
    raw: &str,
) -> adk_core::Result<Uuid> {
    let raw = raw.trim();
    if !raw.is_empty() {
        // native 双形态句柄对齐（镜像 adk-vision toolset/mod.rs:465-502 resolve
        // 的 digest-first 分支）：`sha256:{hex}` 先行——编辑工具结果 JSON 恒携带
        // digest（store_edited），模型链式处理可直接引用（native 用法：前序工具
        // 返回的 digest 即合法句柄）。
        if let Some(hex) = raw.strip_prefix("sha256:") {
            let (tenant, _user, _session) = ids_of(ctx);
            return resolve_digest(&deps.db, tenant, hex).await;
        }
        return Uuid::parse_str(raw).map_err(|e| {
            adk_tool_error(
                "tool.vision.invalid_file",
                format!(
                    "fileId 需为附件 UUID（对话中 [附件 file …] 标记内的 id）或 sha256:<64hex> \
                     digest（视觉工具结果携带）：「{raw}」不是合法句柄（{e}）；\
                     也可省略 fileId 自动引用会话最近一张图片"
                ),
            )
        });
    }
    let (_tenant, _user, session) = ids_of(ctx);
    if session == Uuid::nil() {
        return Err(adk_tool_error(
            "tool.vision.invalid_file",
            "会话上下文缺失：请显式传入 fileId（[附件 file …] 标记内的 UUID）".into(),
        ));
    }
    latest_session_image_id(&deps.db, session)
        .await
        .map_err(|e| adk_tool_error("tool.vision.read_failed", e.to_string()))?
        .ok_or_else(|| {
            adk_tool_error(
                "tool.vision.invalid_file",
                "会话内没有可自动引用的图片附件：请先贴图或上传图片后再调用（省略 fileId 即引用最近一张），\
                 或显式传入 fileId（[附件 file …] 标记内的 UUID）"
                    .into(),
            )
        })
}

/// digest 句柄解析（native 对齐，镜像 adk-vision toolset/mod.rs:473-491 的
/// sha256 分支语义）：`sha256:{64hex}` → attachments 行按 digest 字节定位
///（同租户过滤 + created_at 倒序取最新——同内容多行收敛到最近；行级属主校验
/// 由紧随的 read/read_in_session 承担，与 fileId 路径同一授权面）。native 在
/// 工具集内存 remembered 表定位 digest，我方无进程内媒体记忆表（MediaStore
/// artifact 化登记演进），DB digest 列即定位面。
async fn resolve_digest(db: &db_core::Database, tenant: Uuid, hex: &str) -> adk_core::Result<Uuid> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
    let digest = hex::decode(hex.trim().to_ascii_lowercase())
        .ok()
        .filter(|d| d.len() == 32)
        .ok_or_else(|| {
            adk_tool_error(
                "tool.vision.invalid_file",
                format!(
                    "sha256 digest 需为 64 位 hex（视觉工具结果携带的 sha256:… 值）：「{hex}」"
                ),
            )
        })?;
    let row = db_entities::attachments::Entity::find()
        .filter(db_entities::attachments::Column::TenantId.eq(tenant))
        .filter(db_entities::attachments::Column::Digest.eq(digest))
        .order_by_desc(db_entities::attachments::Column::CreatedAt)
        .one(db.read_conn())
        .await
        .map_err(|e| adk_tool_error("tool.vision.read_failed", e.to_string()))?
        .ok_or_else(|| {
            adk_tool_error(
                "tool.vision.invalid_file",
                "本会话/租户无此 digest 的附件：请引用视觉工具结果或 [附件 file …] 标记内的句柄，\
                 或省略 fileId 自动引用会话最近一张图片"
                    .into(),
            )
        })?;
    Ok(row.id)
}

async fn load_source_image(
    deps: &VisionToolDeps,
    ctx: &Arc<dyn ToolContext>,
    file_id: Uuid,
) -> adk_core::Result<SourceImage> {
    let (_tenant, user, _session) = ids_of(ctx);
    // 附件读取：属主直读；D5 代操作（协作者跑属主会话）经会话属主身份兜底——
    // user_id 即 run 属主，read_in_session 语义与 load_attachments 同款。
    let (bytes, _mime) = match deps.artifacts.read(user, false, file_id).await {
        Ok(v) => v,
        Err(util::AppError::Forbidden) => deps
            .artifacts
            .read_in_session(user, false, file_id, user, true)
            .await
            .map_err(|e| adk_tool_error("tool.vision.read_failed", e.to_string()))?,
        Err(e) => return Err(adk_tool_error("tool.vision.read_failed", e.to_string())),
    };
    SourceImage::decode(&bytes, &DecodeLimits::default())
        .map_err(|e| adk_tool_error("tool.vision.decode_failed", e.to_string()))
}

// ---------------------------------------------------------------------------
// 工具参数 schema（真机 GLM 嵌套参数形态退化根治，tools/builtin/code.rs 同款）：
// FunctionTool::new 默认 parameters_schema=None——模型侧工具声明无 parameters
// 字段，嵌套对象/数值形态只能从散文描述猜。真机实证（会话 01a2c663，部署
// 64943be）：带 fileId 的 crop/redact/annotate 调用嵌套参数整段退化（bbox 缺
// 键/regions 整段缺失/数值字符串化 → tool.vision.invalid_arguments 三连），
// 模型自收敛出「带 fileId 嵌套必丢」的迷信规律（试错 ~90s/9 次失败调用）——
// 真因是声明面无 schema + 解析面零宽容，与 fileId 本身无关（省缺省时模型恰好
// 发了正确形态）。with_parameters_schema 双效（上游 adk-tool arguments.rs 同款
// 语义移植）：① 声明下发参数定义——provider 侧 SchemaAdapter 正规化后随工具
// 声明下发，模型拿到正式 JSON Schema（类型/必填/嵌套结构），退化源头治理；
// ② ArgumentCheck 执行前 coerce_integral_floats（3.0→3 整数浮点归一）。
// lenient=true：不启用 close_object_schemas 严格拒绝——视觉消费方是弱模型，
// 残余畸形（数值字符串化/嵌套对象字符串化）由 handler 宽容 coerce（number_of/
// bbox_of/regions_of）+ 带期望形态示例的错误文案兜（可用性优先；与 code.rs 的
// strict 选择差异登记：那边失败形态是空参数声明缺失、这边是嵌套形态畸形）。
// ---------------------------------------------------------------------------

/// bbox 源像素坐标（四值必填浮点；handler 对数字字符串宽容）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct BBoxSpec {
    /// Left edge in source pixels.
    pub x0: f64,
    /// Top edge in source pixels.
    pub y0: f64,
    /// Right edge in source pixels.
    pub x1: f64,
    /// Bottom edge in source pixels.
    pub y1: f64,
}

/// vision_describe 参数。
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VisionDescribeArgs {
    /// Image handle: an attachment UUID from the "[附件 file …]" marker, or the
    /// `sha256:` digest an earlier vision tool returned. Omit = the session's
    /// most recent image.
    #[serde(default)]
    pub file_id: Option<String>,
    /// The question or instruction about the image.
    pub prompt: String,
}

/// vision_crop 参数。
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VisionCropArgs {
    /// Image handle (attachment UUID or `sha256:` digest); omit = the session's
    /// most recent image.
    #[serde(default)]
    pub file_id: Option<String>,
    /// Region to keep, in source pixels.
    pub bbox: BBoxSpec,
}

/// vision_redact 参数。
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VisionRedactArgs {
    /// Image handle (attachment UUID or `sha256:` digest); omit = the session's
    /// most recent image.
    #[serde(default)]
    pub file_id: Option<String>,
    /// Regions to fill solid black, each in source pixels.
    pub regions: Vec<BBoxSpec>,
}

/// vision_annotate 参数。
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VisionAnnotateArgs {
    /// Image handle (attachment UUID or `sha256:` digest); omit = the session's
    /// most recent image.
    #[serde(default)]
    pub file_id: Option<String>,
    /// Regions to outline, each in source pixels.
    pub regions: Vec<BBoxSpec>,
}

/// vision_describe：图像问答（governed describe——图像经出站门放行，规则与审计
/// 一处裁决；区域定位按后端适配器能力，无适配器时框架拒答区域不瞎猜坐标系）。
pub(crate) fn vision_describe_tool(deps: Arc<VisionToolDeps>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "vision_describe",
            "Ask a vision model about an image (independent of the main conversation). \
             Args: fileId (optional — an attachment UUID shown in the \
             \"[附件 file …]\" marker of the message that carried the image, or the \
             `sha256:` digest an earlier vision tool returned; omitted = the \
             session's most recent image), prompt (the question or \
             instruction). Returns the answer text. \
             Example: {\"prompt\": \"What is in this image?\"} or \
             {\"fileId\": \"01921b2a-…\", \"prompt\": \"图里是什么？\"}.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let deps = Arc::clone(&deps);
                async move {
                    let raw_file_id = args
                        .get("fileId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let prompt = args
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if prompt.is_empty() {
                        return Err(adk_tool_error(
                            "tool.vision.invalid_arguments",
                            "prompt 必填".into(),
                        ));
                    }
                    // 模型能力门先行（非视觉会话直接指路，不读图）；随后 governed
                    // describe（出站门放行 + 远程视觉模型）。
                    let llm_host = describer_llm(&deps, &ctx).await?;
                    let file_id = resolve_file_id(&deps, &ctx, &raw_file_id).await?;
                    let source = load_source_image(&deps, &ctx, file_id).await?;
                    let runtime = runtime_for(&deps, Some(llm_host))?;
                    let cx = vision_cx(&ctx);
                    let spec = DescribeSpec::new(prompt);
                    let out = runtime
                        .describe(&cx, &[&source], &spec)
                        .await
                        .map_err(|e| {
                            adk_tool_error("tool.vision.describe_failed", e.to_string())
                        })?;
                    let text = out
                        .value
                        .text
                        .clone()
                        .unwrap_or_else(|| "（描述无文本结果）".into());
                    Ok(json!({ "answer": text }))
                }
            },
        )
        .with_read_only(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<VisionDescribeArgs>()
        .with_lenient_args(true),
    )
}

/// 编辑产物尾段：Edited.source（编辑后像素）→ PNG → 附件重入库 → 结果 JSON
/// （fileId 供前端产物卡（浏览器经 /api/files/{fileId} 属主读取）与后续视觉工具
/// 链式处理；item 282 B-1：同份 PNG 另写会话 worktree `.tool-results/{sid}/`
/// 副本并回相对 `path`（沙盒可读、无凭证）；B-2：响应给 `markdown` 内嵌形态
/// `![filename](adk-attachment://<fileId>)`，描述同步「原样写进回复正文」约定；
/// 沙盒内无用户凭证，note 明示勿请求 /api/files、勿重画产物图）。
async fn store_edited(
    deps: &VisionToolDeps,
    ctx: &Arc<dyn ToolContext>,
    label: &str,
    edited_source: &SourceImage,
) -> adk_core::Result<Value> {
    let png = edited_source
        .pixels()
        .encode_png()
        .map_err(|e| adk_tool_error("tool.vision.encode_failed", e.to_string()))?;
    if png.len() > EDIT_OUTPUT_BUDGET_BYTES {
        return Err(adk_tool_error(
            "tool.vision.encode_failed",
            format!(
                "编辑产物超过 {0}MB 上限：请缩小裁剪/区域",
                EDIT_OUTPUT_BUDGET_BYTES / (1024 * 1024)
            ),
        ));
    }
    let (tenant, user, session) = ids_of(ctx);
    let digest = *edited_source.digest().as_bytes();
    let mut digest_hex = String::with_capacity(64);
    for b in &digest {
        digest_hex.push_str(&format!("{b:02x}"));
    }
    // 展示名随响应带出（G1 产物桥信号面：bridge_tool_response vision 分支以
    // 响应字段直构 ArtifactCreated + ARTIFACT 行——filename 供前端产物卡标签
    // 与 /api/files Content-Disposition）。
    let filename = format!("vision-{label}-{}.png", Uuid::now_v7().simple());
    // 工作区副本根先行解析（item 282 B-1）：仅解析器在场且会话有 worktree 时
    // 才克隆字节写盘；解析失败/缺席 = 旁路，不阻断工具、响应无 path。
    let workspace_root = deps
        .root_resolver
        .as_ref()
        .and_then(|r| r.root_for(ctx.session_id()));
    let png_for_workspace = workspace_root.as_ref().map(|_| png.clone());
    let ack = deps
        .artifacts
        .store(
            tenant,
            user,
            (session != Uuid::nil()).then_some(session),
            &filename,
            png,
        )
        .await
        .map_err(|e| adk_tool_error("tool.vision.store_failed", e.to_string()))?;
    // 工作区副本落盘（服务端工具进程直写，不经 shell/不给沙盒凭证）：写失败
    // warn 旁路——attachments/对象存储仍是权威存储（fileId/digest 不变）。
    let workspace_path = match (workspace_root, png_for_workspace) {
        (Some(root), Some(bytes)) => {
            write_workspace_copy(&root, ctx.session_id(), &filename, &bytes)
        }
        _ => None,
    };
    let mut out = json!({
        "fileId": ack.id,
        "filename": filename,
        "mime": ack.mime,
        "size": ack.size,
        "digest": format!("sha256:{digest_hex}"),
        // B-2：最终回复内嵌图约定（wire 零改——纯文本 markdown，adk-attachment://
        // 与用户贴图 InlineData uri 锚同 scheme；前端 MdImage 解析拉取）。
        "markdown": format!("![{filename}](adk-attachment://{})", ack.id),
        "note": "产物已自动展示给用户（产物卡）；需要内嵌到回复时把 markdown 字段原样写进正文；沙盒内不要请求 /api/files（无用户登录凭证，必为 401）；不要重画或按坐标重建产物图；若响应含 path，工作区副本可直接用工具/命令读取。",
    });
    if let Some(rel) = workspace_path
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("path".into(), Value::String(rel));
    }
    Ok(out)
}

/// 会话 id 路径片段净化（只留 ASCII 字母数字/`-`/`_`，超 64 截断——与
/// tools::tool_results 会话目录命名同口径；防路径穿越/非法字符）。
fn sanitize_session_part(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if s.is_empty() { "anon".into() } else { s }
}

/// 编辑产物工作区副本（item 282 B-1）：写 `<root>/.tool-results/{sid}/{filename}`，
/// 返回工作区相对路径（统一 `/` 分隔）——`.tool-results` 是框架排除区（不进
/// git 回写/检查点）、跨 run 保留、沙盒授权根内可读。建目录/写盘失败 warn
/// 旁路返回 None（不阻断工具主链）。
fn write_workspace_copy(
    root: &std::path::Path,
    session_key: &str,
    filename: &str,
    png: &[u8],
) -> Option<String> {
    let dir = root
        .join(".tool-results")
        .join(sanitize_session_part(session_key));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(
            dir = %dir.display(),
            error = %e,
            "[vision] 工作区副本建目录失败（旁路，不阻断工具）"
        );
        return None;
    }
    let abs = dir.join(filename);
    if let Err(e) = std::fs::write(&abs, png) {
        tracing::warn!(
            path = %abs.display(),
            error = %e,
            "[vision] 工作区副本落盘失败（旁路，不阻断工具）"
        );
        return None;
    }
    abs.strip_prefix(root)
        .ok()
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
}

/// 数字宽容读取（owner 口径「数字字符串宽容 coerce」）：JSON 数字直取；数字
/// 字符串 parse——弱模型在嵌套对象里把坐标发成 "0" 的形态照常反序列化（框架
/// 参数校验层只 coerce 整数浮点 3.0→3，字符串数字是残余面，由本层收口）。
fn number_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// bbox 参数解析（{x0,y0,x1,y1} 源像素浮点；非法即工具错误——模型可自纠重发）。
/// 宽容面：bbox 可为 JSON 串编码的对象（弱模型字符串化形态还原）、坐标可为
/// 数字字符串；错误文案恒带期望形态示例（模型自纠所需，真机 01a2c663 轮教训
/// ——裸「必填」文案让模型试错 9 次）。
fn bbox_of(v: &Value, label: &str) -> adk_core::Result<BBox> {
    const SHAPE: &str = r#"{"x0":0,"y0":0,"x1":100,"y1":80}"#;
    let hint = |detail: String| {
        adk_tool_error(
            "tool.vision.invalid_arguments",
            format!("{detail}；期望形态：{label} = {SHAPE}（源像素坐标，数字可为字符串）"),
        )
    };
    // 字符串化形态还原（弱模型把嵌套对象发成 JSON 串编码）——owned 中转避免
    // match 臂临时值借用。
    let decoded;
    let obj: &Value = match v {
        Value::Object(_) => v,
        Value::String(s) => {
            decoded = serde_json::from_str::<Value>(s.trim()).map_err(|_| {
                hint(format!(
                    "{label} 需为对象（收到字符串但不是 JSON 对象编码）"
                ))
            })?;
            &decoded
        }
        _ => return Err(hint(format!("{label} 需为对象"))),
    };
    let read = |k: &str| -> adk_core::Result<f64> {
        obj.get(k)
            .and_then(number_of)
            .ok_or_else(|| hint(format!("{label}.{k} 必填（数字，源像素坐标）")))
    };
    let (x0, y0, x1, y1) = (read("x0")?, read("y0")?, read("x1")?, read("y1")?);
    Ok(BBox::new(x0 as f32, y0 as f32, x1 as f32, y1 as f32))
}

async fn run_edit(
    deps: &VisionToolDeps,
    ctx: &Arc<dyn ToolContext>,
    file_id: Uuid,
    op: EditOp,
    label: &'static str,
) -> adk_core::Result<Value> {
    let source = load_source_image(deps, ctx, file_id).await?;
    let runtime = runtime_for(deps, None)?;
    let cx = vision_cx(ctx);
    let out = runtime
        .edit(&cx, &source, &op, &adk_vision::CallOptions::default())
        .await
        .map_err(|e| adk_tool_error("tool.vision.edit_failed", e.to_string()))?;
    // 溯源（镜像 Provenance::Derived 同构——产物 digest 进结果；ArtifactRef 挂
    // MediaStore 版本面，artifact:// uri 演进随 MediaStore 归并登记）
    store_edited(deps, ctx, label, &out.value.source).await
}

/// 编辑工具入参的原始 fileId 串（缺省/显式均可——解析统一走
/// [`resolve_file_id`]：显式直用兼容 + 缺省回会话最近一张图）。数字形态宽容
/// 归一（弱模型把句柄发成 JSON 数字的残余形态——to_string 后 UUID 解析自然
/// 拒绝或收敛，不静默降缺省）。
fn raw_file_id_of(args: &Value) -> String {
    match args.get("fileId") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// regions 参数解析（对象数组，元素经 [`bbox_of`]）；字符串化数组宽容还原，
/// 错误文案带期望形态示例。
fn regions_of(args: &Value) -> adk_core::Result<Vec<BBox>> {
    const SHAPE: &str = r#"[{"x0":0,"y0":0,"x1":100,"y1":80}, …]"#;
    let hint = |detail: String| {
        adk_tool_error(
            "tool.vision.invalid_arguments",
            format!("{detail}；期望形态：regions = {SHAPE}（源像素坐标）"),
        )
    };
    let arr = match args.get("regions") {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) => serde_json::from_str::<Vec<Value>>(s.trim())
            .map_err(|_| hint("regions 需为数组（收到字符串但不是 JSON 数组编码）".into()))?,
        _ => return Err(hint("regions 必填（数组）".into())),
    };
    let mut out = Vec::with_capacity(arr.len());
    for r in &arr {
        out.push(bbox_of(r, "region")?);
    }
    Ok(out)
}

/// vision_crop：裁剪（源像素 bbox）。
pub(crate) fn vision_crop_tool(deps: Arc<VisionToolDeps>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "vision_crop",
            "Crop an image to a box. Args: fileId (optional — an attachment \
             UUID from the \"[附件 file …]\" marker, or the `sha256:` digest an \
             earlier vision tool returned; omitted = the session's \
             most recent image), bbox {x0,y0,x1,y1} (source pixels). Returns \
             the new attachment's fileId, digest, a `markdown` field \
             (![name](adk-attachment://<fileId>)) and, when a workspace is \
             available, a relative `path` to a workspace copy. The result is \
             shown to the user as an artifact card automatically; to embed \
             the image inline in your final reply, copy the `markdown` field \
             verbatim into your reply text; do not redraw or reconstruct the \
             output image (do not copy pixels via shell) and do not fetch it \
             via /api/files (the sandbox has no user credentials); chain on \
             the returned fileId/digest for further edits. \
             Example: {\"fileId\": \"01921b2a-…\", \"bbox\": \
             {\"x0\": 0, \"y0\": 0, \"x1\": 200, \"y1\": 120}}.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let deps = Arc::clone(&deps);
                async move {
                    let file_id = resolve_file_id(&deps, &ctx, &raw_file_id_of(&args)).await?;
                    let bbox = bbox_of(
                        args.get("bbox").ok_or_else(|| {
                            adk_tool_error(
                                "tool.vision.invalid_arguments",
                                "bbox 必填；期望形态：bbox = {\"x0\":0,\"y0\":0,\"x1\":100,\"y1\":80}（源像素坐标）"
                                    .into(),
                            )
                        })?,
                        "bbox",
                    )?;
                    run_edit(&deps, &ctx, file_id, EditOp::Crop { bbox }, "crop").await
                }
            },
        )
        .with_read_only(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<VisionCropArgs>()
        .with_lenient_args(true),
    )
}

/// vision_redact：区域填黑（不可逆 redaction）。
pub(crate) fn vision_redact_tool(deps: Arc<VisionToolDeps>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "vision_redact",
            "Redact regions of an image by filling them solid black \
             (irreversible). Args: fileId (optional — an attachment UUID \
             from the \"[附件 file …]\" marker, or the `sha256:` digest an \
             earlier vision tool returned; omitted = the session's most \
             recent image), regions: array of {x0,y0,x1,y1} boxes in source \
             pixels. Returns the new attachment's fileId, digest, a `markdown` \
             field (![name](adk-attachment://<fileId>)) and, when a workspace \
             is available, a relative `path` to a workspace copy. The result \
             is shown to the user as an artifact card automatically; to embed \
             the image inline in your final reply, copy the `markdown` field \
             verbatim into your reply text; do not redraw or reconstruct the \
             output image (do not copy pixels via shell) and do not fetch it \
             via /api/files (the sandbox has no user credentials); chain on \
             the returned fileId/digest for further edits. \
             Example: {\"fileId\": \"01921b2a-…\", \"regions\": \
             [{\"x0\": 10, \"y0\": 10, \"x1\": 90, \"y1\": 40}]}.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let deps = Arc::clone(&deps);
                async move {
                    let file_id = resolve_file_id(&deps, &ctx, &raw_file_id_of(&args)).await?;
                    let op = EditOp::Redact {
                        regions: regions_of(&args)?,
                        color: Rgba([0, 0, 0, 255]),
                    };
                    run_edit(&deps, &ctx, file_id, op, "redact").await
                }
            },
        )
        .with_read_only(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<VisionRedactArgs>()
        .with_lenient_args(true),
    )
}

/// vision_annotate：框选标注（bbox 描框，红线 3px——框内像素不变）。
pub(crate) fn vision_annotate_tool(deps: Arc<VisionToolDeps>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "vision_annotate",
            "Draw red box outlines over regions of an image (pixels inside \
             unchanged). Args: fileId (optional — an attachment UUID from \
             the \"[附件 file …]\" marker, or the `sha256:` digest an earlier \
             vision tool returned; omitted = the session's most recent \
             image), regions: array of {x0,y0,x1,y1} boxes in source \
             pixels. Returns the new attachment's fileId, digest, a `markdown` \
             field (![name](adk-attachment://<fileId>)) and, when a workspace \
             is available, a relative `path` to a workspace copy. The result \
             is shown to the user as an artifact card automatically; to embed \
             the image inline in your final reply, copy the `markdown` field \
             verbatim into your reply text; do not redraw or reconstruct the \
             output image (do not copy pixels via shell) and do not fetch it \
             via /api/files (the sandbox has no user credentials); chain on \
             the returned fileId/digest for further edits. \
             Example: {\"regions\": [{\"x0\": 10, \"y0\": 10, \
             \"x1\": 90, \"y1\": 40}]}.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let deps = Arc::clone(&deps);
                async move {
                    let file_id = resolve_file_id(&deps, &ctx, &raw_file_id_of(&args)).await?;
                    let overlays = regions_of(&args)?
                        .into_iter()
                        .map(|bbox| Overlay::Box {
                            bbox,
                            color: Rgba([220, 38, 38, 255]),
                            thickness: 3,
                        })
                        .collect();
                    run_edit(
                        &deps,
                        &ctx,
                        file_id,
                        EditOp::Annotate { overlays },
                        "annotate",
                    )
                    .await
                }
            },
        )
        .with_read_only(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<VisionAnnotateArgs>()
        .with_lenient_args(true),
    )
}

/// 装配入口：四工具注册（feature `vision` + `[vision].enabled` 双层在场才注册；
/// 域关闭零注册——工具缺席模型自然不调用）。pub 面 = 域装配与集成测试共用
///（run 级 E2E 需真工具注册进 deps.tools，域装配语义不变）。
pub fn register_vision_tools(reg: &mut tools::ToolRegistry, deps: Arc<VisionToolDeps>) {
    reg.register(vision_describe_tool(Arc::clone(&deps)));
    reg.register(vision_crop_tool(Arc::clone(&deps)));
    reg.register(vision_redact_tool(Arc::clone(&deps)));
    reg.register(vision_annotate_tool(deps));
}

#[cfg(all(test, feature = "vision"))]
mod tests {
    use super::*;
    use adk_core::{CallbackContext, Content, ReadonlyContext};
    use base64::Engine as _;
    use sea_orm::{ActiveModelTrait, Set};
    use std::sync::Arc as StdArc;

    /// 工具上下文占位（app/user/session 三元组寻址——vision 工具据此读附件与
    /// 解析会话模型）。
    struct TestToolCtx {
        app: String,
        user: String,
        session: String,
    }
    impl ReadonlyContext for TestToolCtx {
        fn invocation_id(&self) -> &str {
            "t"
        }
        fn agent_name(&self) -> &str {
            "t"
        }
        fn user_id(&self) -> &str {
            &self.user
        }
        fn app_name(&self) -> &str {
            &self.app
        }
        fn session_id(&self) -> &str {
            &self.session
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            static EMPTY: std::sync::OnceLock<Content> = std::sync::OnceLock::new();
            EMPTY.get_or_init(|| Content::new("user"))
        }
    }
    impl CallbackContext for TestToolCtx {
        fn artifacts(&self) -> Option<StdArc<dyn adk_core::Artifacts>> {
            None
        }
    }
    #[async_trait::async_trait]
    impl ToolContext for TestToolCtx {
        fn function_call_id(&self) -> &str {
            "t-call"
        }
        fn actions(&self) -> adk_core::EventActions {
            adk_core::EventActions::default()
        }
        fn set_actions(&self, _actions: adk_core::EventActions) {}
        async fn search_memory(
            &self,
            _query: &str,
        ) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
            Ok(Vec::new())
        }
    }

    fn png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap_or_else(|e| panic!("png 编码: {e}"));
        buf.into_inner()
    }

    /// 夹具：临时库 + 真 DbModelSource（vision 建档模型）+ ArtifactService
    ///（local 对象存储系统临时目录）+ 全局 mock 视觉模型。
    async fn fixture() -> (
        Arc<VisionToolDeps>,
        Uuid,
        Uuid,
        Uuid,
        Arc<llm::test_support::MockLlm>,
        std::path::PathBuf,
    ) {
        struct KProvider;
        impl util::crypto::KeyProvider for KProvider {
            fn master_key(&self) -> util::AppResult<[u8; 32]> {
                Ok([7u8; 32])
            }
        }
        let dir =
            std::env::temp_dir().join(format!("adk-vision-tools-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let dsn = format!(
            "sqlite://{}?mode=rwc",
            dir.join("t.db").display().to_string().replace('\\', "/")
        );
        let db = db_core::Database::connect(&config::DatabaseSection {
            backend: "sqlite".into(),
            dsn,
        })
        .await
        .unwrap_or_else(|e| panic!("db: {e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("migrate: {e}"));
        // 组织基座行（FK 父链：providers.owner_user_id → users）
        let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
        let tenant = org.tenant;
        let user = org.owner;
        // 会话行（attachments.session_id FK + MediaScope 定位——项目/供应商锚齐）
        let project =
            db_entities::fixtures::seed_project(db.conn(), org.tenant, org.team, org.owner).await;
        let provider_row =
            db_entities::fixtures::seed_provider(db.conn(), org.tenant, org.team, org.owner).await;
        let session = Uuid::now_v7();
        let now = chrono::Utc::now();
        db_entities::sessions::ActiveModel {
            id: Set(session),
            tenant_id: Set(tenant),
            owner_user_id: Set(user),
            team_id: Set(org.team),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            project_id: Set(project),
            provider_id: Set(provider_row),
            title: Set(Some("vision-tools-test".into())),
            model_id: Set(None),
            settings: Set(None),
            source: Set(1),
            fork_session_id: Set(None),
            fork_ordinal: Set(None),
            last_active_at: Set(now),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("session 行: {e}"));
        // 建档：provider（真信封密钥）+ vision 模型（租户默认）
        let provider_id = Uuid::now_v7();
        let sealed = util::crypto::envelope::seal(
            &[7u8; 32],
            b"sk-vision-tools",
            &llm::api_key_aad(tenant, provider_id),
        )
        .unwrap_or_else(|e| panic!("seal: {e}"));
        db_entities::llm_providers::ActiveModel {
            id: Set(provider_id),
            tenant_id: Set(tenant),
            name: Set("vision-tools-prov".into()),
            protocol: Set(1),
            base_url: Set("https://vision-mock.example.test/v1".into()),
            api_key_enc: Set(Some(sealed)),
            key_suffix: Set(None),
            enabled: Set(true),
            team_id: Set(org.team),
            visibility: Set(1),
            owner_user_id: Set(user),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("prov: {e}"));
        let model_id = Uuid::now_v7();
        db_entities::llm_models::ActiveModel {
            id: Set(model_id),
            tenant_id: Set(tenant),
            provider_id: Set(provider_id),
            model_key: Set("vision-mock".into()),
            display_name: Set("视觉 mock".into()),
            capabilities: Set(Some(serde_json::json!({
                "context_window": 64_000u64,
                "vision": true,
                "thinking": true,
            }))),
            default_chat_model_id: Set(Some(model_id)),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("model: {e}"));

        let artifacts = Arc::new(ArtifactService::new(
            transcript::storage::ObjectStorage::new(&config::StorageSection {
                backend: "local".into(),
                endpoint: dir.join("obj").display().to_string(),
                bucket: String::new(),
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("storage: {e}")),
            db.clone(),
        ));
        let resolver = Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
            db.clone(),
            Arc::new(KProvider),
        ))));
        let mock = Arc::new(llm::test_support::MockLlm::new(
            "vision-mock",
            vec![vec![{
                let mut r = adk_core::LlmResponse::new(
                    Content::new("model").with_text("图中是一个纯色方块"),
                );
                r.turn_complete = true;
                r
            }]],
        ));
        llm::test_support::install_default(mock.clone() as Arc<dyn adk_core::Llm>);
        let deps = Arc::new(VisionToolDeps::new(artifacts, resolver, db));
        (deps, tenant, user, session, mock, dir)
    }

    /// 五段串行（install_default 全局 mock 跨用例互斥——并行装各自 mock 会竞态
    /// 覆盖，ChatPage 流测试同款教训）：describe 正链 → crop 产物链 → 非视觉拒绝
    /// → 缺省 fileId 四腿（最近锚/兜底/缺席指引/非法教学）。
    #[tokio::test]
    async fn vision_tools_governed_paths() {
        vision_describe_answers_via_governed_runtime().await;
        vision_crop_produces_stored_derived_attachment().await;
        vision_tools_refuse_non_vision_session_model().await;
        vision_describe_defaults_to_latest_pasted_image().await;
        vision_describe_defaults_falls_back_to_session_bound_attachment().await;
        vision_describe_default_absent_guides_error().await;
        vision_describe_malformed_file_id_teaches_marker_form().await;
        vision_digest_handle_chains_from_edit_result().await;
        vision_edit_tools_accept_file_id_with_nested_args().await;
        vision_edit_tools_coerce_stringified_args().await;
        vision_edit_tool_defaults_when_file_id_omitted().await;
        vision_edit_tools_descriptions_forbid_redraw_and_files_probe().await;
        vision_edit_writes_workspace_copy_png_and_relative_path().await;
        vision_edit_without_workspace_degrades_without_path().await;
        vision_tools_declare_parameter_schemas().await;
    }

    async fn vision_describe_answers_via_governed_runtime() {
        let (deps, tenant, user, session, mock, dir) = fixture().await;
        let png = png_bytes(4, 4, [10, 20, 30, 255]);
        let ack = deps
            .artifacts
            .store(tenant, user, None, "src.png", png)
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let out = tool
            .execute(
                ctx,
                serde_json::json!({ "fileId": ack.id, "prompt": "图里是什么？" }),
            )
            .await
            .unwrap_or_else(|e| panic!("describe 执行: {e}"));
        assert_eq!(out["answer"], "图中是一个纯色方块", "描述回答: {out}");
        assert_eq!(mock.recorded().len(), 1, "一次模型调用");
        // 出站面自证：模型请求携带 InlineData（放行后的图）+ 轻量 prompt
        let req = &mock.recorded()[0];
        let has_image = req.contents.iter().any(|c| {
            c.parts
                .iter()
                .any(|p| matches!(p, adk_core::Part::InlineData { mime_type, .. } if mime_type.starts_with("image/")))
        });
        assert!(has_image, "描述请求携带图像 InlineData");
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn vision_crop_produces_stored_derived_attachment() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let png = png_bytes(8, 6, [1, 2, 3, 255]);
        let ack = deps
            .artifacts
            .store(tenant, user, Some(session), "src.png", png)
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = vision_crop_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let out = tool
            .execute(
                ctx,
                serde_json::json!({
                    "fileId": ack.id,
                    "bbox": { "x0": 0.0, "y0": 0.0, "x1": 4.0, "y1": 6.0 },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop 执行: {e}"));
        let file_id = out["fileId"].as_str().unwrap_or_default().to_string();
        assert!(!file_id.is_empty(), "crop 产出新 fileId: {out}");
        let new_id = Uuid::parse_str(&file_id).unwrap_or_else(|e| panic!("uuid: {e}"));
        let (bytes, mime) = deps
            .artifacts
            .read(user, false, new_id)
            .await
            .unwrap_or_else(|e| panic!("产物读回: {e}"));
        assert_eq!(mime, "image/png");
        // 裁剪维度 = bbox（4×6）
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("格式: {e}"))
            .into_dimensions()
            .unwrap_or_else(|e| panic!("dims: {e}"));
        assert_eq!((w, h), (4, 6), "裁剪维度：{w}×{h}");
        // B-0：note 校正（item 282）——明示产物卡已展示、勿请求 /api/files（沙盒无
        // 凭证恒 401）、勿重画/按坐标重建产物图。
        let note = out["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("产物卡"),
            "note 应明示产物已自动展示为产物卡: {note}"
        );
        assert!(
            !note.contains("可经 /api/files"),
            "note 不得诱导经 /api/files 读取: {note}"
        );
        assert!(
            note.contains("不要请求 /api/files") && note.contains("401"),
            "note 应明示沙盒无凭证、勿请求 /api/files: {note}"
        );
        assert!(
            note.contains("不要重画") && note.contains("重建"),
            "note 应明示勿重画/按坐标重建产物图: {note}"
        );
        // B-2：markdown 内嵌字段（adk-attachment://<fileId>，label=filename）。
        let filename = out["filename"].as_str().unwrap_or_default();
        assert_eq!(
            out["markdown"].as_str(),
            Some(format!("![{filename}](adk-attachment://{file_id})").as_str()),
            "markdown 字段应为 adk-attachment:// 内嵌形态: {out}"
        );
        assert!(
            note.contains("markdown") && note.contains("内嵌"),
            "note 应指路把 markdown 字段原样写进正文: {note}"
        );
        // B-1：未注入 root_resolver（fail-open 缺省）→ 响应无 path（既有调用面不破）。
        assert!(
            out.get("path").is_none(),
            "无 root_resolver 时不得产出 path: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 测试用会话根解析器桩（固定根；None = 无 worktree/未解析）。
    struct StubRootResolver(Option<std::path::PathBuf>);
    impl tools::SessionRootResolver for StubRootResolver {
        fn roots_for(&self, _session_id: &str) -> Option<tools::SessionRootSet> {
            self.0.clone().map(|root| tools::SessionRootSet {
                workspace: root.clone(),
                writable: vec![root.clone()],
                read_only: Vec::new(),
                read_grant_roots: None,
                anchor_table: None,
            })
        }
    }

    /// 执行一次 crop 的最小装配（源图 8×6 上传 + 裁剪 4×6；可注入根解析器）。
    async fn run_crop_with(
        deps: &Arc<VisionToolDeps>,
        tenant: Uuid,
        user: Uuid,
        session: Uuid,
        ack_id: &str,
    ) -> Value {
        let tool = vision_crop_tool(Arc::clone(deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        tool.execute(
            ctx,
            serde_json::json!({
                "fileId": ack_id,
                "bbox": { "x0": 0.0, "y0": 0.0, "x1": 4.0, "y1": 6.0 },
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("crop 执行: {e}"))
    }

    /// B-1：注入 root_resolver（装配点同款）→ 编辑产物同步落会话 worktree
    /// `.tool-results/{session}/vision-crop-*.png`，响应带相对 path 且文件字节与
    /// 附件产物一致（同一份 PNG）、可解出裁剪维度。
    async fn vision_edit_writes_workspace_copy_png_and_relative_path() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let png = png_bytes(8, 6, [1, 2, 3, 255]);
        let ack = deps
            .artifacts
            .store(tenant, user, Some(session), "src.png", png)
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let ws_root = dir.join("worktree");
        std::fs::create_dir_all(&ws_root).unwrap_or_else(|e| panic!("mkdir ws: {e}"));
        let deps = Arc::new(
            VisionToolDeps::new(
                Arc::clone(&deps.artifacts),
                Arc::clone(&deps.resolver),
                deps.db.clone(),
            )
            .with_root_resolver(Arc::new(StubRootResolver(Some(ws_root.clone())))),
        );
        let out = run_crop_with(&deps, tenant, user, session, &ack.id).await;
        let rel = out
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("应带相对 path: {out}"));
        let filename = out["filename"].as_str().unwrap_or_default();
        assert_eq!(
            rel,
            format!(".tool-results/{session}/{filename}"),
            "path 应为工作区相对 .tool-results/{{session}}/ 形态: {rel}"
        );
        assert!(
            !rel.contains('\\') && !rel.starts_with('/') && !rel.contains(':'),
            "path 必须相对且 `/` 分隔（宿主绝对根零出面）: {rel}"
        );
        let abs = ws_root.join(rel);
        assert!(abs.is_file(), "工作区副本应落盘: {}", abs.display());
        let copied = std::fs::read(&abs).unwrap_or_else(|e| panic!("读副本: {e}"));
        // 字节 = 同一份 PNG：与附件重入库产物逐字节一致。
        let new_id = Uuid::parse_str(out["fileId"].as_str().unwrap_or_default())
            .unwrap_or_else(|e| panic!("uuid: {e}"));
        let (stored, _mime) = deps
            .artifacts
            .read(user, false, new_id)
            .await
            .unwrap_or_else(|e| panic!("产物读回: {e}"));
        assert_eq!(copied, stored, "工作区副本字节应等于附件产物 PNG");
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&copied))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("格式: {e}"))
            .into_dimensions()
            .unwrap_or_else(|e| panic!("dims: {e}"));
        assert_eq!((w, h), (4, 6), "工作区副本应为裁剪后 4×6 PNG");
        let note = out["note"].as_str().unwrap_or_default();
        assert!(note.contains("path"), "note 应指路工作区副本 path: {note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-1 降级两形态：① resolver 存在但会话无 worktree（root_for=None）
    /// ② 写盘失败（根是普通文件）——工具仍成功、有 fileId/markdown、无 path。
    async fn vision_edit_without_workspace_degrades_without_path() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let png = png_bytes(8, 6, [4, 5, 6, 255]);
        let ack = deps
            .artifacts
            .store(tenant, user, Some(session), "src.png", png)
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        // ① root_for → None（会话未 acquire/无 worktree）
        let deps_none = Arc::new(
            VisionToolDeps::new(
                Arc::clone(&deps.artifacts),
                Arc::clone(&deps.resolver),
                deps.db.clone(),
            )
            .with_root_resolver(Arc::new(StubRootResolver(None))),
        );
        let out = run_crop_with(&deps_none, tenant, user, session, &ack.id).await;
        assert!(
            out.get("fileId").and_then(Value::as_str).is_some(),
            "无 worktree 仍须成功返回 fileId: {out}"
        );
        assert!(
            out.get("path").is_none(),
            "无 worktree 不得产出 path: {out}"
        );
        assert!(
            out["markdown"]
                .as_str()
                .is_some_and(|m| m.contains("adk-attachment://")),
            "无 worktree 仍给 markdown 字段: {out}"
        );
        // ② 写盘失败：根路径是普通文件 → create_dir_all 失败 → 旁路
        let blocked = dir.join("not-a-dir");
        std::fs::write(&blocked, b"x").unwrap_or_else(|e| panic!("写占位: {e}"));
        let deps_bad = Arc::new(
            VisionToolDeps::new(
                Arc::clone(&deps.artifacts),
                Arc::clone(&deps.resolver),
                deps.db.clone(),
            )
            .with_root_resolver(Arc::new(StubRootResolver(Some(blocked)))),
        );
        let out = run_crop_with(&deps_bad, tenant, user, session, &ack.id).await;
        assert!(
            out.get("fileId").and_then(Value::as_str).is_some(),
            "写盘失败不得阻断工具: {out}"
        );
        assert!(out.get("path").is_none(), "写盘失败应省略 path: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-0：vision 三编辑工具 description 同步校正——明示结果自动以产物卡展示、
    /// 禁止重画/重建、禁止请求 /api/files（防模型走 401→重画循环）。
    async fn vision_edit_tools_descriptions_forbid_redraw_and_files_probe() {
        let (deps, .., dir) = fixture().await;
        for tool in [
            vision_crop_tool(Arc::clone(&deps)),
            vision_redact_tool(Arc::clone(&deps)),
            vision_annotate_tool(Arc::clone(&deps)),
        ] {
            let desc = tool.description();
            assert!(
                desc.contains("artifact card"),
                "{} 描述应明示产物卡自动展示: {desc}",
                tool.name()
            );
            assert!(
                desc.contains("do not redraw"),
                "{} 描述应禁止重画产物图: {desc}",
                tool.name()
            );
            assert!(
                desc.contains("/api/files"),
                "{} 描述应明示勿请求 /api/files: {desc}",
                tool.name()
            );
            // B-2：描述须给内嵌约定（markdown 字段原样写进回复 + scheme）。
            assert!(
                desc.contains("markdown") && desc.contains("adk-attachment://"),
                "{} 描述应说明 markdown 字段与 adk-attachment:// 内嵌约定: {desc}",
                tool.name()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn vision_tools_refuse_non_vision_session_model() {
        struct KProvider;
        impl util::crypto::KeyProvider for KProvider {
            fn master_key(&self) -> util::AppResult<[u8; 32]> {
                Ok([7u8; 32])
            }
        }
        let dir =
            std::env::temp_dir().join(format!("adk-vision-tools-nv-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let dsn = format!(
            "sqlite://{}?mode=rwc",
            dir.join("t.db").display().to_string().replace('\\', "/")
        );
        let db = db_core::Database::connect(&config::DatabaseSection {
            backend: "sqlite".into(),
            dsn,
        })
        .await
        .unwrap_or_else(|e| panic!("db: {e}"));
        db_migration::migrate(&db)
            .await
            .unwrap_or_else(|e| panic!("migrate: {e}"));
        let org = db_entities::fixtures::seed_org_new(db.conn(), false).await;
        let tenant = org.tenant;
        let user = org.owner;
        // 会话行（attachments.session_id FK + MediaScope 定位——项目/供应商锚齐）
        let project =
            db_entities::fixtures::seed_project(db.conn(), org.tenant, org.team, org.owner).await;
        let provider_row =
            db_entities::fixtures::seed_provider(db.conn(), org.tenant, org.team, org.owner).await;
        let session = Uuid::now_v7();
        let now = chrono::Utc::now();
        db_entities::sessions::ActiveModel {
            id: Set(session),
            tenant_id: Set(tenant),
            owner_user_id: Set(user),
            team_id: Set(org.team),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            project_id: Set(project),
            provider_id: Set(provider_row),
            title: Set(Some("vision-tools-test".into())),
            model_id: Set(None),
            settings: Set(None),
            source: Set(1),
            fork_session_id: Set(None),
            fork_ordinal: Set(None),
            last_active_at: Set(now),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("session 行: {e}"));
        let provider_id = Uuid::now_v7();
        let sealed = util::crypto::envelope::seal(
            &[7u8; 32],
            b"sk-nv",
            &llm::api_key_aad(tenant, provider_id),
        )
        .unwrap_or_else(|e| panic!("seal: {e}"));
        db_entities::llm_providers::ActiveModel {
            id: Set(provider_id),
            tenant_id: Set(tenant),
            name: Set("nv-prov".into()),
            protocol: Set(1),
            base_url: Set("https://nv.example.test/v1".into()),
            api_key_enc: Set(Some(sealed)),
            key_suffix: Set(None),
            enabled: Set(true),
            team_id: Set(org.team),
            visibility: Set(1),
            owner_user_id: Set(user),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("prov: {e}"));
        let model_id = Uuid::now_v7();
        db_entities::llm_models::ActiveModel {
            id: Set(model_id),
            tenant_id: Set(tenant),
            provider_id: Set(provider_id),
            model_key: Set("text-only".into()),
            display_name: Set("纯文本".into()),
            capabilities: Set(Some(serde_json::json!({
                "context_window": 64_000u64,
                "vision": false,
                "thinking": false,
            }))),
            default_chat_model_id: Set(Some(model_id)),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("model: {e}"));
        let artifacts = Arc::new(ArtifactService::new(
            transcript::storage::ObjectStorage::new(&config::StorageSection {
                backend: "local".into(),
                endpoint: dir.join("obj").display().to_string(),
                bucket: String::new(),
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("storage: {e}")),
            db.clone(),
        ));
        let resolver = Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
            db.clone(),
            Arc::new(KProvider),
        ))));
        llm::test_support::install_default(Arc::new(llm::test_support::MockLlm::new(
            "nv-mock",
            vec![],
        )) as Arc<dyn adk_core::Llm>);
        let deps = Arc::new(VisionToolDeps::new(artifacts, resolver, db));
        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let out = tool
            .execute(
                ctx,
                serde_json::json!({ "fileId": Uuid::now_v7().to_string(), "prompt": "q" }),
            )
            .await;
        let err = out.err().unwrap_or_else(|| panic!("非视觉会话应拒绝"));
        assert!(
            err.message.contains("不支持图片输入"),
            "错误文案指路换视觉模型：{err}"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// base64 引用锚（digest 字段形态锁——防未用 import 告警的等价消费位）。
    #[test]
    fn base64_engine_reference() {
        let enc = base64::engine::general_purpose::STANDARD.encode(b"anchor");
        assert_eq!(enc, "YW5jaG9y");
    }

    // 修法 ① 缺省引用四腿（由 vision_tools_governed_paths 串行驱动——全局 mock
    // 互斥纪律，见该测试注释）。

    /// 带 codec 行锚的两轮贴图事件落库（user_content_of 注锚形态：Text +
    /// InlineData{uri=adk-attachment://, annotations{fileId,…}}——真 event_to_row
    /// 走行，锚形状与主链一致）。
    async fn append_anchored_image_turn(
        ts: &transcript::TranscriptStore,
        session: Uuid,
        file_id: &str,
        text: &str,
    ) {
        let mut ev = adk_core::Event::new("root");
        ev.llm_response.content = Some(adk_core::Content {
            role: "user".into(),
            parts: vec![
                adk_core::Part::Text {
                    text: text.to_string(),
                },
                adk_core::Part::InlineData {
                    mime_type: "image/png".into(),
                    data: png_bytes(2, 2, [0, 0, 0, 255]),
                    uri: Some(format!("adk-attachment://{file_id}")),
                    annotations: Some(serde_json::json!({
                        "fileId": file_id,
                        "mime": "image/png",
                    })),
                },
            ],
        });
        let mut rows = vec![session::store::codec::event_to_row(&ev, "")];
        ts.append(session, &mut rows)
            .await
            .unwrap_or_else(|e| panic!("codec 行落库: {e}"));
    }

    fn transcript_store_of(
        db: &db_core::Database,
        dir: &std::path::Path,
    ) -> transcript::TranscriptStore {
        transcript::TranscriptStore::new(
            db.clone(),
            transcript::storage::ObjectStorage::new(&config::StorageSection {
                backend: "local".into(),
                endpoint: dir.join("obj").display().to_string(),
                bucket: String::new(),
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("storage: {e}")),
        )
    }

    /// 描述请求携带的图像首 part → RGBA 中心像素（均匀色图缩放不变——像素级
    /// 判别「解析到哪张」）。
    fn describer_image_center_pixel(mock: &llm::test_support::MockLlm) -> [u8; 4] {
        let req = &mock.recorded()[0];
        let data = req
            .contents
            .iter()
            .flat_map(|c| c.parts.iter())
            .find_map(|p| match p {
                adk_core::Part::InlineData {
                    mime_type, data, ..
                } if mime_type.starts_with("image/") => Some(data.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("描述请求应携带图像 InlineData"));
        let img = image::ImageReader::new(std::io::Cursor::new(&data))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("格式: {e}"))
            .decode()
            .unwrap_or_else(|e| panic!("解码: {e}"))
            .to_rgba8();
        img.get_pixel(img.width() / 2, img.height() / 2).0
    }

    /// 贴图主流程（两轮带图消息）→ describe 无 fileId → 缺省解析「最近一张」：
    /// 像素级判别命中后锚（蓝），先锚（红）不命中。
    async fn vision_describe_defaults_to_latest_pasted_image() {
        let (deps, tenant, user, session, mock, dir) = fixture().await;
        let older = deps
            .artifacts
            .store(
                tenant,
                user,
                None,
                "older.png",
                png_bytes(4, 4, [200, 40, 40, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("older 上传: {e}"));
        let newer = deps
            .artifacts
            .store(
                tenant,
                user,
                None,
                "newer.png",
                png_bytes(8, 6, [30, 60, 200, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("newer 上传: {e}"));
        let ts = transcript_store_of(&deps.db, &dir);
        append_anchored_image_turn(&ts, session, &older.id, "第一张").await;
        append_anchored_image_turn(&ts, session, &newer.id, "第二张").await;

        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        // 缺陷原始形态：模型不带 fileId 调用（QA 三轮 blocked 面）
        let out = tool
            .execute(ctx, serde_json::json!({ "prompt": "图里是什么？" }))
            .await
            .unwrap_or_else(|e| panic!("describe 缺省执行: {e}"));
        assert_eq!(
            out["answer"], "图中是一个纯色方块",
            "缺省引用描述成功: {out}"
        );
        let px = describer_image_center_pixel(&mock);
        assert_eq!(
            px,
            [30, 60, 200, 255],
            "缺省解析命中最近锚（newer 蓝），非先锚（红 [200,40,40]）：{px:?}"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 兜底源：无 codec 行锚、但 attachments 行绑会话（视觉工具产物
    /// store_edited / 工作区抄送形态）→ 缺省解析命中该行。
    async fn vision_describe_defaults_falls_back_to_session_bound_attachment() {
        let (deps, tenant, user, session, mock, dir) = fixture().await;
        deps.artifacts
            .store(
                tenant,
                user,
                Some(session),
                "vision-crop-product.png",
                png_bytes(5, 5, [90, 200, 60, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let out = tool
            .execute(ctx, serde_json::json!({ "prompt": "描述这张" }))
            .await
            .unwrap_or_else(|e| panic!("describe 兜底执行: {e}"));
        assert_eq!(out["answer"], "图中是一个纯色方块", "兜底源描述成功: {out}");
        assert_eq!(
            describer_image_center_pixel(&mock),
            [90, 200, 60, 255],
            "兜底解析命中会话绑定行"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 无锚无绑定 → 缺省拒绝并指路（贴图/显式 fileId 双引导），零模型调用。
    async fn vision_describe_default_absent_guides_error() {
        let (deps, tenant, user, session, mock, dir) = fixture().await;
        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let err = tool
            .execute(ctx, serde_json::json!({ "prompt": "q" }))
            .await
            .err()
            .unwrap_or_else(|| panic!("无图会话应拒绝"));
        assert!(
            err.message.contains("请先贴图"),
            "缺省缺图文案指路上传/贴图：{err}"
        );
        assert!(
            err.message.contains("fileId"),
            "文案保留显式 fileId 引导：{err}"
        );
        assert!(
            mock.recorded().is_empty(),
            "缺图缺省路径零模型调用（能力门先行、读图前置拒绝）"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 显式非法值（QA 实测「latest」形态）→ 教学文案指认 [附件 file …] 标记
    /// 来源 + 缺省用法，模型可自纠重发。
    async fn vision_describe_malformed_file_id_teaches_marker_form() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let tool = vision_describe_tool(Arc::clone(&deps));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        let err = tool
            .execute(
                ctx,
                serde_json::json!({ "fileId": "latest", "prompt": "q" }),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("非法 fileId 应拒绝"));
        assert!(
            err.message.contains("[附件 file"),
            "错误文案指认标记来源：{err}"
        );
        assert!(
            err.message.contains("最近一张"),
            "文案带缺省用法教学：{err}"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// digest 句柄链式处理（native 用法对齐——镜像 toolset/tools.rs:564-567 编辑
    /// 结果返回 digest、模型直接以下序工具的 image 句柄引用）：crop 结果 JSON 的
    /// `sha256:…` digest → vision_describe 直用该 digest → 描述成功。
    async fn vision_digest_handle_chains_from_edit_result() {
        let (deps, tenant, user, session, mock, dir) = fixture().await;
        let ack = deps
            .artifacts
            .store(
                tenant,
                user,
                Some(session),
                "chain-src.png",
                png_bytes(8, 6, [1, 2, 3, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let ctx: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: tenant.to_string(),
            user: user.to_string(),
            session: session.to_string(),
        });
        // 第一腿：crop（显式 fileId）→ 结果 JSON 携带 digest（native 链式货币）
        let crop = vision_crop_tool(Arc::clone(&deps));
        let crop_out = crop
            .execute(
                StdArc::new(TestToolCtx {
                    app: tenant.to_string(),
                    user: user.to_string(),
                    session: session.to_string(),
                }),
                serde_json::json!({
                    "fileId": ack.id,
                    "bbox": { "x0": 0.0, "y0": 0.0, "x1": 4.0, "y1": 6.0 },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop 执行: {e}"));
        let digest = crop_out["digest"].as_str().unwrap_or_default().to_string();
        assert!(
            digest.starts_with("sha256:") && digest.len() == 71,
            "crop 结果携带 sha256 digest（链式句柄）：{crop_out}"
        );
        // 第二腿：describe 直用该 digest（native「前序工具返回的 digest 即合法
        // 句柄」用法）→ 成功
        let tool = vision_describe_tool(Arc::clone(&deps));
        let out = tool
            .execute(
                ctx,
                serde_json::json!({ "fileId": digest, "prompt": "图里是什么？" }),
            )
            .await
            .unwrap_or_else(|e| panic!("describe digest 句柄执行: {e}"));
        assert_eq!(
            out["answer"], "图中是一个纯色方块",
            "digest 句柄描述成功: {out}"
        );
        assert_eq!(
            mock.recorded().len(),
            1,
            "digest 句柄经 describer 一轮模型调用"
        );
        llm::test_support::reset_default();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归锁 ④-a（fileId 与嵌套参数同传契约 + 真机退化形态锁）。
    ///
    /// 如实口径（定点评审 D1 纠偏）：前两段（crop/redact/annotate 良构对象
    /// 数字形态 + fileId）锁的是「fileId 与嵌套参数同传照常工作」的主契约
    /// ——该形态在修复前的旧代码上也成功（无 schema 校验、数字照单全收），
    /// 对本次修复零区分度，不作「修复前失败」宣称。真机实证（会话
    /// 01a2c663）是 GLM 在多参数嵌套调用下的**形态退化**：缺键/整段缺失/
    /// 数值字符串化——后段退化腿锁修复真区分面：数值字符串化与字符串化
    /// regions 在旧代码必红（as_f64/as_array 失败）、新代码经宽容 coerce
    /// 全绿；整段缺失（bbox/regions）新旧均拒，锁新文案带期望形态示例
    /// （模型可自纠——真机裸「必填」文案让模型试错 9 次）。
    async fn vision_edit_tools_accept_file_id_with_nested_args() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let ack = deps
            .artifacts
            .store(
                tenant,
                user,
                None,
                "nested-src.png",
                png_bytes(10, 8, [5, 10, 15, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let ctx = || -> StdArc<dyn ToolContext> {
            StdArc::new(TestToolCtx {
                app: tenant.to_string(),
                user: user.to_string(),
                session: session.to_string(),
            })
        };
        // ── 主契约段（良构形态 + fileId；对修复零区分度，防同传面回退）──
        let crop = vision_crop_tool(Arc::clone(&deps));
        let out = crop
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "bbox": { "x0": 0, "y0": 0, "x1": 5, "y1": 4 },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop fileId+嵌套: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "crop 成功: {out}"
        );
        let redact = vision_redact_tool(Arc::clone(&deps));
        let out = redact
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "regions": [{ "x0": 1, "y0": 1, "x1": 3, "y1": 2 }],
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("redact fileId+嵌套: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "redact 成功: {out}"
        );
        let annotate = vision_annotate_tool(Arc::clone(&deps));
        let out = annotate
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "regions": [{ "x0": 0, "y0": 0, "x1": 10, "y1": 8 }],
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("annotate fileId+嵌套: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "annotate 成功: {out}"
        );
        // ── 真机退化段（GLM 形态退化 × fileId 同传；修复区分面）──
        // 退化一：数值字符串化（bbox 坐标全为字符串数字——旧码 as_f64 必红）
        let out = crop
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "bbox": { "x0": "0", "y0": "0", "x1": "5", "y1": "4" },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop 数值字符串化 bbox 应经宽容 coerce 成功: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "数值字符串化 crop 成功: {out}"
        );
        // 退化二：字符串化 regions（JSON 串编码数组 + fileId 同传——旧码
        // as_array 必红；test 2 同型腿无 fileId，本腿补同传面）
        let out = annotate
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "regions": r#"[{"x0": 0, "y0": 0, "x1": 10, "y1": 8}]"#,
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("annotate 字符串化 regions 应经宽容还原成功: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "字符串化 regions 同传 fileId 成功: {out}"
        );
        // 退化三：regions 整段缺失（新旧均拒——锁新文案带期望形态示例）
        let err = redact
            .execute(ctx(), serde_json::json!({ "fileId": ack.id }))
            .await
            .err()
            .unwrap_or_else(|| panic!("regions 整段缺失应拒绝"));
        assert!(
            err.message.contains("期望形态") && err.message.contains("regions"),
            "整段缺失文案带期望形态示例：{err}"
        );
        // 退化四：bbox 整段缺失（同上——文案示例锁）
        let err = crop
            .execute(ctx(), serde_json::json!({ "fileId": ack.id }))
            .await
            .err()
            .unwrap_or_else(|| panic!("bbox 整段缺失应拒绝"));
        assert!(
            err.message.contains("期望形态") && err.message.contains("bbox"),
            "bbox 整段缺失文案带期望形态示例：{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归锁 ④-b（残余畸形形态宽容面）：数字字符串（"0"→0.0）与嵌套对象/
    /// 数组字符串化（JSON 串编码）照常反序列化——弱模型在 schema 下发后仍
    /// 可能发出的形态，handler 宽容 coerce 收口。
    async fn vision_edit_tools_coerce_stringified_args() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let ack = deps
            .artifacts
            .store(
                tenant,
                user,
                None,
                "stringy-src.png",
                png_bytes(10, 8, [5, 10, 15, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let ctx = || -> StdArc<dyn ToolContext> {
            StdArc::new(TestToolCtx {
                app: tenant.to_string(),
                user: user.to_string(),
                session: session.to_string(),
            })
        };
        let crop = vision_crop_tool(Arc::clone(&deps));
        let out = crop
            .execute(
                ctx(),
                serde_json::json!({
                    "fileId": ack.id,
                    "bbox": r#"{"x0": "0", "y0": "0", "x1": "5", "y1": "4"}"#,
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop 字符串化 bbox: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "crop 成功: {out}"
        );
        let annotate = vision_annotate_tool(Arc::clone(&deps));
        let out = annotate
            .execute(
                ctx(),
                serde_json::json!({
                    "regions": r#"[{"x0": "0", "y0": "0", "x1": "10", "y1": "8"}]"#,
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("annotate 字符串化 regions: {e}"));
        assert!(
            !out["fileId"].as_str().unwrap_or_default().is_empty(),
            "annotate 成功: {out}"
        );
        // 宽容面外的畸形仍给期望形态示例（③ 文案带示例——可自纠）
        let err = annotate
            .execute(ctx(), serde_json::json!({ "regions": [{ "x0": 0 }] }))
            .await
            .err()
            .unwrap_or_else(|| panic!("缺键应拒绝"));
        assert!(
            err.message.contains("期望形态") && err.message.contains("y0 必填"),
            "错误文案带期望形态示例：{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归锁 ④-c（省缺省形态——编辑工具侧）：crop 不带 fileId → 缺省解析
    /// 最近一张图（codec 行锚主源）→ 裁剪成功，产物维度 = 锚图的 bbox。
    async fn vision_edit_tool_defaults_when_file_id_omitted() {
        let (deps, tenant, user, session, _mock, dir) = fixture().await;
        let ack = deps
            .artifacts
            .store(
                tenant,
                user,
                None,
                "default-src.png",
                png_bytes(8, 6, [40, 50, 60, 255]),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let ts = transcript_store_of(&deps.db, &dir);
        append_anchored_image_turn(&ts, session, &ack.id, "要裁的图").await;
        let tool = vision_crop_tool(Arc::clone(&deps));
        let out = tool
            .execute(
                StdArc::new(TestToolCtx {
                    app: tenant.to_string(),
                    user: user.to_string(),
                    session: session.to_string(),
                }),
                serde_json::json!({
                    "bbox": { "x0": 0, "y0": 0, "x1": 4, "y1": 6 },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("crop 缺省执行: {e}"));
        let file_id = out["fileId"].as_str().unwrap_or_default().to_string();
        assert!(!file_id.is_empty(), "缺省 crop 产出新附件: {out}");
        let (bytes, mime) = deps
            .artifacts
            .read(
                user,
                false,
                Uuid::parse_str(&file_id).unwrap_or_else(|e| panic!("uuid: {e}")),
            )
            .await
            .unwrap_or_else(|e| panic!("产物读回: {e}"));
        assert_eq!(mime, "image/png");
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("格式: {e}"))
            .into_dimensions()
            .unwrap_or_else(|e| panic!("dims: {e}"));
        assert_eq!((w, h), (4, 6), "缺省解析命中锚图（8×6 裁 4×6）：{w}×{h}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 声明面锁：四工具 parameters_schema 在场且形态正确（properties/required/
    /// 嵌套对象类型）——模型侧工具声明携带正式 JSON Schema（本修复的根因面，
    /// 防声明面回归回退到散文猜形态）。
    async fn vision_tools_declare_parameter_schemas() {
        let (deps, .., dir) = fixture().await;
        let assert_number = |v: &Value, what: &str| {
            assert_eq!(
                v.get("type").and_then(Value::as_str),
                Some("number"),
                "{what} 应为 number 类型: {v}"
            );
        };
        let describe = vision_describe_tool(Arc::clone(&deps));
        let s = describe
            .parameters_schema()
            .unwrap_or_else(|| panic!("describe 应有参数 schema"));
        assert!(
            s["properties"]["fileId"].is_object(),
            "describe 声明 fileId（可选）: {s}"
        );
        assert!(
            s["properties"]["prompt"].is_object(),
            "describe 声明 prompt: {s}"
        );
        assert!(
            s["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "prompt")),
            "prompt 必填: {s}"
        );
        let crop = vision_crop_tool(Arc::clone(&deps));
        let s = crop
            .parameters_schema()
            .unwrap_or_else(|| panic!("crop 应有参数 schema"));
        assert_number(&s["properties"]["bbox"]["properties"]["x0"], "bbox.x0");
        assert_number(&s["properties"]["bbox"]["properties"]["y1"], "bbox.y1");
        assert!(
            s["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "bbox")),
            "bbox 必填: {s}"
        );
        for tool in [
            vision_redact_tool(Arc::clone(&deps)),
            vision_annotate_tool(Arc::clone(&deps)),
        ] {
            let s = tool
                .parameters_schema()
                .unwrap_or_else(|| panic!("{} 应有参数 schema", tool.name()));
            assert_number(
                &s["properties"]["regions"]["items"]["properties"]["x0"],
                "regions[].x0",
            );
            assert!(
                s["required"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|v| v == "regions")),
                "regions 必填: {s}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
