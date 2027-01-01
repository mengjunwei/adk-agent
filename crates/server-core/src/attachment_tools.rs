//! 附件落工作区工具（item 282 B-3，设计书 §3.3）：`save_attachment_to_workspace`
//! ——把用户在对话中上传的图片/文件从附件服务读回字节，落一份副本到会话
//! worktree 的 `.tool-results/{session_id}/`，回工作区相对 `path`，供沙盒内
//! shell/文件工具本地处理或复制。
//!
//! 设计坐标（与设计书硬约束一一对应）：
//! - **受控通道，不是凭证通道**：沙盒无用户登录凭证（`/api/files` 必 401），
//!   方案 X/Y（向沙盒注入 token / 开内部 HTTP 免鉴权口）已被设计书否决（§3.4
//!   / D-282-6）；本工具由服务端工具进程读附件字节并直写工作区，模型只拿相对
//!   `path`，零新鉴权面、零新端点、wire 零改动。
//! - **授权面**：`ArtifactService::read_in_session` 同款（D5 语义：属主 ∨ 平台
//!   管理员 ∨ 会话可写∧附件属主==会话属主；单源实现见 attachments::artifact）。
//!   工具上下文三元组 = (app_name=租户, user_id=run 属主, session_id=会话)：
//!   会话行必须存在、属于当前租户、且属主 == user（评审 L3 防御纵深——显式闭合
//!   未来「代操作协作者 ctx」经 requester==附件属主分支把自己附件写进他人会话
//!   worktree 的旁路；当前全部 ToolContext 生产路径 run 属主恒取会话属主，
//!   http-api routes/run.rs ledger ④，故行为零变化）。读取传 requester=user、
//!   is_platform_admin=false、session_owner_user_id=session 行属主（DB 解析）、
//!   session_can_write=(会话属主==user)——与 vision 工具 `load_source_image`
//!   同款授权面。他人附件/不存在/无权限一律映射**同一**错误文案（不泄露存在性
//!   细节）。
//! - **落点**：`<worktree>/.tool-results/{session}/…`（B-1 同款 helper
//!   [`crate::tool_workspace::write_tool_result_copy`]）——框架排除区（不进 git
//!   回写/检查点）、跨 run 保留、位于会话 writable 授权根内故沙盒 shell 可读。
//!   写失败/无 worktree 一律干净工具错误（与 B-1 旁路降级不同：本工具的全部
//!   语义就是落盘，不能静默降级）。
//! - **体积上限**：[`SAVE_ATTACHMENT_MAX_BYTES`]（16 MiB；用户上传上限 20MB 见
//!   `attachments::artifact::MAX_UPLOAD_BYTES`——16–20MB 区间的大附件拒绝且不落
//!   半截文件（校验先于任何写入，写入走原子替换）；工具 description 明示上限）。
//!   读前预检（评审 O1）：走 attachments 有界读取变体——先按附件行 size / 对象
//!   存储 HEAD 元信息判长，超限在**整读前**拒绝（零整读、零落盘）；放行路径返回
//!   对象存储 `Bytes`（零 `Vec` 复制，直接供落盘）。
//! - **路径安全**：`path?` 仅允许 `.tool-results/{session}/` 内的相对文件名/
//!   子路径——绝对路径/`..` 穿越/盘符冒号/控制字符拒绝，段内非法字符消毒；
//!   符号链接/目录联接由 helper 逐段拒绝 + canonical 包含断言兜底。
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use sea_orm::EntityTrait;
use serde_json::{Value, json};
use uuid::Uuid;

use attachments::artifact::{ArtifactService, BoundedAttachment};

use crate::tool_workspace::{
    WriteCopyError, normalize_requested_path, sanitize_file_segment, sanitize_session_part,
    write_tool_result_copy,
};

/// 单次落盘体积上限：16 MiB（与 `tools::ToolResultStore` 单文件保存上限 16MiB
/// 同口径；用户上传上限 20MB——16–20MB 区间附件拒绝，见模块文档）。
pub(crate) const SAVE_ATTACHMENT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 附件工具集装配依赖（server-core 装配段构造；pub 面 = 集成测试同款装配）。
pub struct AttachmentToolDeps {
    /// 附件字节读取（与 vision 工具/HTTP 代理读共享同一 ArtifactService 实例）。
    pub(crate) artifacts: Arc<ArtifactService>,
    /// 会话行查询（会话属主/租户三元组自洽校验——read_in_session 的
    /// session_owner_user_id 来源）。
    pub(crate) db: db_core::Database,
    /// 会话根解析器（`SessionRootResolver`，装配点注入 workspace glue；None/未
    /// 解析 = 无 worktree，工具返回 workspace_unavailable 干净错误）。
    pub(crate) root_resolver: Option<Arc<dyn tools::SessionRootResolver>>,
}

impl AttachmentToolDeps {
    pub fn new(artifacts: Arc<ArtifactService>, db: db_core::Database) -> Self {
        Self {
            artifacts,
            db,
            root_resolver: None,
        }
    }

    /// 注入会话根解析器（与 vision B-1 / BinaryArtifactTool 五注入点同锚：
    /// workspace glue）。直构测试可省略（None → 无工作区错误路径）。
    pub fn with_root_resolver(mut self, resolver: Arc<dyn tools::SessionRootResolver>) -> Self {
        self.root_resolver = Some(resolver);
        self
    }
}

/// save_attachment_to_workspace 参数（schema 声明下发——与 vision 四工具同款
/// `with_parameters_schema` + `with_lenient_args`；弱模型残余畸形由 handler
/// 宽容收口）。
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SaveAttachmentArgs {
    /// Attachment handle: the attachment UUID shown in the "[附件 file …]"
    /// marker of the message that carried the upload (or a fileId returned by
    /// an earlier tool). Only attachments owned by the current conversation's
    /// user can be saved.
    pub file_id: String,
    /// Optional relative file name or subpath inside `.tool-results/<session>/`
    /// (e.g. `photo.png` or `input/photo.png`). Omit (or leave empty) to keep
    /// the attachment's own file name. Absolute paths, `..` traversal and
    /// drive/stream colons are rejected; unsafe name characters are sanitized.
    #[serde(default)]
    pub path: Option<String>,
}

fn adk_tool_error(code: &'static str, message: String) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Tool,
        adk_core::ErrorCategory::InvalidInput,
        code,
        message,
    )
}

fn invalid_args(message: String) -> adk_core::AdkError {
    adk_tool_error("tool.attachment.invalid_arguments", message)
}

/// 附件不可用统一文案（不存在/他人/无权限**同一**错误——不泄露存在性细节）。
fn attachment_unavailable() -> adk_core::AdkError {
    adk_tool_error(
        "tool.attachment.unavailable",
        "附件不可用或当前会话无权读取：fileId 须为当前会话消息中 [附件 file …] 标记内的附件 UUID\
         （不存在、他人附件或未在当前会话上下文中出现的附件一律拒绝）"
            .into(),
    )
}

/// 工具上下文三元组 (租户, 用户, 会话)——三者均须为有效非 nil UUID（fail-closed：
/// 上下文畸形不做任何读取/写入）。
fn ids_of(ctx: &Arc<dyn ToolContext>) -> adk_core::Result<(Uuid, Uuid, Uuid)> {
    let parse = |raw: &str, what: &str| {
        Uuid::parse_str(raw)
            .ok()
            .filter(|u| *u != Uuid::nil())
            .ok_or_else(|| {
                adk_tool_error(
                    "tool.attachment.invalid_context",
                    format!("工具上下文缺少有效的{what}，无法确定附件归属/会话工作区"),
                )
            })
    };
    let tenant = parse(ctx.app_name(), "租户身份")?;
    let user = parse(ctx.user_id(), "用户身份")?;
    let session = parse(ctx.session_id(), "会话身份")?;
    Ok((tenant, user, session))
}

/// 会话行解析（三元组自洽 + read_in_session 的 session_owner_user_id 来源）：
/// 会话行必须存在、属于当前租户、且**属主 == ctx.user**（L3 防御纵深：当前全部
/// ToolContext 生产路径恒满足——run 属主统一取会话属主 ledger ④；显式校验闭合
/// 未来「代操作协作者 ctx」把自己的附件写进他人会话 worktree 的旁路）。失败与
/// 附件授权无关，错误文案不含附件信息。
async fn session_owner_of(
    deps: &AttachmentToolDeps,
    tenant: Uuid,
    user: Uuid,
    session: Uuid,
) -> adk_core::Result<Uuid> {
    let row = db_entities::sessions::Entity::find_by_id(session)
        .one(deps.db.read_conn())
        .await
        .map_err(|e| {
            adk_tool_error(
                "tool.attachment.read_failed",
                format!("读取会话上下文失败：{e}"),
            )
        })?
        .ok_or_else(|| {
            adk_tool_error(
                "tool.attachment.invalid_context",
                "当前会话上下文无效（会话不存在），无法保存附件到工作区".into(),
            )
        })?;
    if row.tenant_id != tenant {
        return Err(adk_tool_error(
            "tool.attachment.invalid_context",
            "当前会话上下文无效（会话不属于当前租户），无法保存附件到工作区".into(),
        ));
    }
    if row.owner_user_id != user {
        return Err(adk_tool_error(
            "tool.attachment.invalid_context",
            "当前会话上下文无效（工具用户身份不是会话属主），无法保存附件到工作区".into(),
        ));
    }
    Ok(row.owner_user_id)
}

/// 附件读取（授权面 = ArtifactService::read_in_session 同款）：NotFound/Forbidden
/// 统一映射 [`attachment_unavailable`]；其余（存储/摘要/DB）映射 read_failed。
/// 走**有界**读取变体（B-3 评审 O1）：超限对象在整读前按行 size / 对象 HEAD
/// 元信息拒绝（[`BoundedAttachment::TooLarge`]，零整读），放行路径返回对象存储
/// `Bytes`（零 `Vec` 复制）。
async fn read_attachment(
    deps: &AttachmentToolDeps,
    user: Uuid,
    session_owner: Uuid,
    file_id: Uuid,
) -> adk_core::Result<BoundedAttachment> {
    // run 属主=会话属主（ledger ④，session_owner_of 已显式校验相等）：属主运行
    // → 会话写权成立。
    let session_can_write = session_owner == user;
    deps.artifacts
        .read_in_session_with_filename_bounded(
            user,
            false,
            file_id,
            session_owner,
            session_can_write,
            SAVE_ATTACHMENT_MAX_BYTES,
        )
        .await
        .map_err(|e| match e {
            util::AppError::NotFound | util::AppError::Forbidden => attachment_unavailable(),
            other => adk_tool_error(
                "tool.attachment.read_failed",
                format!("读取附件字节失败：{other}"),
            ),
        })
}

/// 超限错误（16MB 上限口径文案；`size` 来自行 size / 对象 HEAD 元信息或读后复核）。
fn too_large_error(size: u64) -> adk_core::AdkError {
    adk_tool_error(
        "tool.attachment.too_large",
        format!(
            "附件体积 {size} 字节超过本工具上限 {}MB（{} 字节），未写入工作区；\
             请换用更小的文件或在原处处理",
            SAVE_ATTACHMENT_MAX_BYTES / (1024 * 1024),
            SAVE_ATTACHMENT_MAX_BYTES
        ),
    )
}

/// mime → 默认扩展名（仅当默认文件名无扩展名时补——便于 shell 工具按后缀识别）。
fn ext_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        m if m.starts_with("text/") => "txt",
        _ => "bin",
    }
}

/// 默认文件名（`path` 省略/空白时）：附件展示名（item 316 G7 D-316-10：
/// `display_name` 优先、保大小写且上传时已 sanitize；存量 NULL 行回落对象 key
/// 末段小写）再经本工具消毒——消毒为空则回落 `attachment-{fileId}`；无扩展名时
/// 按 mime 补默认后缀。
fn default_file_name(original: &str, file_id: &Uuid, mime: &str) -> String {
    let base = sanitize_file_segment(original).unwrap_or_else(|| format!("attachment-{file_id}"));
    if base.contains('.') {
        base
    } else {
        format!("{base}.{}", ext_for_mime(mime))
    }
}

/// path 入参读取（缺省/Null/空白 = None = 用附件原名；非字符串 → 非法路径）。
fn path_arg_of(args: &Value) -> adk_core::Result<Option<String>> {
    match args.get("path") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(adk_tool_error(
            "tool.attachment.invalid_path",
            "path 需为字符串（相对文件名或子路径，例：photo.png、input/photo.png）".into(),
        )),
    }
}

/// fileId 入参读取（字符串或数字宽容——弱模型把句柄发成 JSON 数字的残余形态；
/// 缺失/空白交调用方报必填）。
fn raw_file_id_of(args: &Value) -> String {
    match args.get("fileId") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn adk_write_error(err: WriteCopyError, session_part: &str) -> adk_core::AdkError {
    match err {
        WriteCopyError::UnsafePath(reason) => adk_tool_error(
            "tool.attachment.invalid_path",
            format!(
                "目标路径被拒绝（安全校验）：{reason}；path 只允许 .tool-results/{session_part}/ \
                 内的相对文件名或子路径（例：photo.png、input/photo.png）"
            ),
        ),
        WriteCopyError::Io(reason) => adk_tool_error(
            "tool.attachment.write_failed",
            format!("附件写入会话工作区失败：{reason}"),
        ),
    }
}

/// save_attachment_to_workspace 执行体（工具闭包委托——便于单测直调语义之外
/// 仍以 Tool::execute 入口覆盖）。
async fn execute_save(
    deps: &AttachmentToolDeps,
    ctx: &Arc<dyn ToolContext>,
    args: &Value,
) -> adk_core::Result<Value> {
    // ① fileId 解析（必填；语法非法给出教学文案——不与授权错误混同）
    let raw_file_id = raw_file_id_of(args);
    if raw_file_id.is_empty() {
        return Err(invalid_args(
            "fileId 必填：取消息中 [附件 file …] 标记内的附件 UUID（例：{\"fileId\": \"01921b2a-…\"}）"
                .into(),
        ));
    }
    let file_id = Uuid::parse_str(&raw_file_id).map_err(|e| {
        invalid_args(format!(
            "fileId 需为附件 UUID（消息中 [附件 file …] 标记内的 id）：「{raw_file_id}」不合法（{e}）；\
             例：{{\"fileId\": \"01921b2a-…\"}}"
        ))
    })?;

    // ② 上下文三元组 + 会话行（租户/属主自洽——属主 == ctx.user 防御纵深）
    let (tenant, user, session) = ids_of(ctx)?;
    let session_owner = session_owner_of(deps, tenant, user, session).await?;
    let session_key = ctx.session_id().to_string();
    let session_part = sanitize_session_part(&session_key);

    // ③ path 入参先行校验（显式 path 非法即拒，不做任何读取/写入）；缺省在读完
    //    附件后按原名生成
    let requested = path_arg_of(args)?;
    let explicit_components = match requested {
        Some(raw) => Some(normalize_requested_path(&raw, &session_part).map_err(|reason| {
            adk_tool_error(
                "tool.attachment.invalid_path",
                format!(
                    "path 不合法：{reason}；path 只允许 .tool-results/{session_part}/ 内的相对文件名\
                     或子路径（例：photo.png、input/photo.png；空/省略则用附件原名）"
                ),
            )
        })?),
        None => None,
    };

    // ④ 会话工作区根（worktree）：未装配/未解析 → 干净错误（不落 legacy 共享根）
    let root = deps
        .root_resolver
        .as_ref()
        .and_then(|r| r.root_for(&session_key))
        .ok_or_else(|| {
            adk_tool_error(
                "tool.attachment.workspace_unavailable",
                "当前会话没有可用的工作区（worktree 未就绪或未装配）：无法把附件保存到工作区，\
                 请稍后重试"
                    .into(),
            )
        })?;

    // ⑤ 读附件（read_in_session 授权面 + digest 校验）：有界读取——行 size / 对象
    //    HEAD 元信息预检 16MiB 上限（O1：超限在**整读前**拒绝，零整读零落盘）；
    //    放行路径返回对象存储 Bytes（零 Vec 复制，直接供落盘使用）。
    let (bytes, mime, original_name) =
        match read_attachment(deps, user, session_owner, file_id).await? {
            BoundedAttachment::Read {
                bytes,
                mime,
                filename,
            } => (bytes, mime, filename),
            BoundedAttachment::TooLarge { size } => return Err(too_large_error(size)),
        };

    // ⑥ 目标相对组件（显式 path 或默认文件名）
    let components = match explicit_components {
        Some(comps) => comps,
        None => vec![default_file_name(&original_name, &file_id, &mime)],
    };

    // ⑦ 落盘（逐段安全校验 + 原子写）+ 相对 path 回执
    let rel = write_tool_result_copy(&root, &session_key, &components, &bytes)
        .map_err(|e| adk_write_error(e, &session_part))?;
    let filename = components.last().cloned().unwrap_or_default();
    Ok(json!({
        "fileId": file_id.to_string(),
        "filename": filename,
        "mime": mime,
        "size": bytes.len(),
        "path": rel,
        "note": "附件字节已写入会话工作区（path 为工作区相对路径，统一 / 分隔；.tool-results 属框架排除区，\
                 跨轮保留且不进 git/检查点）；在 shell/文件工具中直接按该 path 读取或处理，\
                 不要把文件内容打印进回复，也不要请求 /api/files（沙盒无用户登录凭证，必为 401）。",
    }))
}

/// save_attachment_to_workspace 工具构造（description 写明何时用/上限/禁止面：
/// 用户上传图或文件需沙盒本地处理时必须先调本工具拿 path，再在 shell 里读该
/// path；不要把字节打印进消息；不要走 /api/files）。
pub(crate) fn save_attachment_to_workspace_tool(deps: Arc<AttachmentToolDeps>) -> Arc<dyn Tool> {
    Arc::new(
        FunctionTool::new(
            "save_attachment_to_workspace",
            "Save an attachment (a user-uploaded image/file, or a file whose \
             fileId came from an earlier tool) from the conversation into the \
             session workspace so shell commands and file tools can read, \
             process or copy it locally. Use this whenever the user's uploaded \
             image/file must be handled inside the sandbox: first call this \
             tool to get a workspace-relative `path`, then read/process that \
             `path` in shell or file tools (do not print file bytes into the \
             reply, and do not fetch /api/files from the sandbox — it has no \
             user credentials and returns 401). Args: fileId (required — the \
             attachment UUID from the \"[附件 file …]\" marker of the message \
             that carried the upload; only attachments owned by the current \
             conversation's user can be saved), path (optional — a relative \
             file name or subpath inside .tool-results/<session>/; omit to \
             keep the attachment's own file name; absolute paths, `..` \
             traversal and drive/stream colons are rejected; unsafe name \
             characters are sanitized; use `/` separators). Returns the \
             workspace-relative `path` (forward-slash separated, readable \
             inside the sandbox authorization root), plus filename, mime and \
             size. Files larger than 16MB are refused. \
             Example: {\"fileId\": \"01921b2a-…\"} or \
             {\"fileId\": \"01921b2a-…\", \"path\": \"input/photo.png\"}.",
            move |ctx: Arc<dyn ToolContext>, args: Value| {
                let deps = Arc::clone(&deps);
                async move { execute_save(&deps, &ctx, &args).await }
            },
        )
        .with_read_only(true)
        .with_effect(ToolEffect::ReadOnly)
        .with_parameters_schema::<SaveAttachmentArgs>()
        .with_lenient_args(true),
    )
}

/// 装配入口（builtin 注册表，attachments feature 在场即挂——本工具不依赖
/// vision feature/开关：用户上传的非图文件同样是目标场景）。pub 面 = 域装配
/// 与集成测试共用。
pub fn register_attachment_tools(reg: &mut tools::ToolRegistry, deps: Arc<AttachmentToolDeps>) {
    reg.register(save_attachment_to_workspace_tool(deps));
}

#[cfg(all(test, feature = "attachments"))]
mod tests {
    use super::*;
    use adk_core::{CallbackContext, Content, ReadonlyContext};
    use sea_orm::{ActiveModelTrait, Set};
    use std::path::PathBuf;
    use std::sync::Arc as StdArc;

    /// 工具上下文占位（app/user/session 三元组寻址）。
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

    /// 测试用会话根解析器桩（固定根；None = 无 worktree/未解析）。
    struct StubRootResolver(Option<PathBuf>);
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

    struct Fixture {
        dir: PathBuf,
        db: db_core::Database,
        artifacts: Arc<ArtifactService>,
        tenant: Uuid,
        owner: Uuid,
        session: Uuid,
        root: PathBuf,
    }

    impl Fixture {
        fn ctx(&self, user: Uuid) -> StdArc<dyn ToolContext> {
            StdArc::new(TestToolCtx {
                app: self.tenant.to_string(),
                user: user.to_string(),
                session: self.session.to_string(),
            })
        }

        fn deps(&self) -> Arc<AttachmentToolDeps> {
            Arc::new(
                AttachmentToolDeps::new(Arc::clone(&self.artifacts), self.db.clone())
                    .with_root_resolver(Arc::new(StubRootResolver(Some(self.root.clone())))),
            )
        }

        fn base_dir(&self) -> PathBuf {
            self.root
                .join(".tool-results")
                .join(self.session.to_string())
        }
    }

    /// 夹具：临时目录 + 临时 SQLite（真迁移）+ 组织/项目/供应商/会话行 + 本地
    /// 对象存储 ArtifactService + 会话工作区桩根。
    async fn fixture() -> Fixture {
        let dir =
            std::env::temp_dir().join(format!("adk-attachment-tools-{}", Uuid::now_v7().simple()));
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
        let owner = org.owner;
        let team = org.team;
        let project = db_entities::fixtures::seed_project(db.conn(), tenant, team, owner).await;
        let provider = db_entities::fixtures::seed_provider(db.conn(), tenant, team, owner).await;
        let session = Uuid::now_v7();
        let now = chrono::Utc::now();
        db_entities::sessions::ActiveModel {
            id: Set(session),
            tenant_id: Set(tenant),
            owner_user_id: Set(owner),
            team_id: Set(team),
            visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
            project_id: Set(project),
            provider_id: Set(provider),
            title: Set(Some("attachment-tools-test".into())),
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
        let root = dir.join("worktree");
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("mkdir ws: {e}"));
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
        Fixture {
            dir,
            db,
            artifacts,
            tenant,
            owner,
            session,
            root,
        }
    }

    /// 追加第二个用户（他人附件属主——attachments.owner_user_id FK）。
    async fn seed_other_user(db: &db_core::Database) -> Uuid {
        let user = Uuid::now_v7();
        db_entities::users::ActiveModel {
            id: Set(user),
            username: Set(Some(format!("other-{}", user.simple()))),
            password_hash: Set("x".into()),
            display_name: Set("他人".into()),
            is_platform_admin: Set(false),
            created_at: Set(chrono::Utc::now()),
            disabled_at: Set(None),
        }
        .insert(db.conn())
        .await
        .unwrap_or_else(|e| panic!("他人用户插入失败: {e}"));
        user
    }

    fn png_bytes() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap_or_else(|e| panic!("png 编码: {e}"));
        buf.into_inner()
    }

    async fn run(
        tool: Arc<dyn Tool>,
        ctx: StdArc<dyn ToolContext>,
        args: Value,
    ) -> adk_core::Result<Value> {
        tool.execute(ctx, args).await
    }

    /// 五段串行：正链（默认名/显式 path/子路径/前缀剥离/覆盖）→ 授权拒绝（他人/
    /// 不存在同文案无落盘）→ 缺参与语法 → 上限 → 路径穿越/符号链接 → 工作区缺席
    /// → schema/description 锁。
    #[tokio::test]
    async fn save_attachment_to_workspace_governed_paths() {
        save_writes_bytes_and_returns_relative_path().await;
        save_honors_explicit_path_and_default_fallback().await;
        save_default_name_keeps_device_name_neutralized_upload_key().await;
        save_rejects_foreign_and_missing_attachments_without_writes().await;
        save_rejects_missing_or_malformed_file_id().await;
        save_rejects_oversize_without_partial_file().await;
        save_rejects_traversal_and_symlink_paths().await;
        save_reports_workspace_unavailable_without_resolver().await;
        save_rejects_invalid_session_context().await;
        save_tool_declares_schema_and_guidance().await;
    }

    /// 正链：本人附件 → 默认文件名（展示名 `display_name` 优先、保大小写、sanitize）
    /// 落 `.tool-results/{sid}/`，响应 path 相对/`/` 分隔/可读回字节一致；note 明示禁止面。
    async fn save_writes_bytes_and_returns_relative_path() {
        let fx = fixture().await;
        let png = png_bytes();
        let ack = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "My Report.PNG", png.clone())
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let out = run(tool, fx.ctx(fx.owner), json!({ "fileId": ack.id }))
            .await
            .unwrap_or_else(|e| panic!("save 执行: {e}"));
        let sid = fx.session.to_string();
        let rel = out["path"].as_str().unwrap_or_default();
        assert_eq!(
            rel,
            format!(".tool-results/{sid}/My_Report.PNG"),
            "默认路径应为 .tool-results/{{session}}/{{附件展示名(display_name 保大小写 sanitize)}}: {out}"
        );
        assert!(
            !rel.contains('\\') && !rel.starts_with('/') && !rel.contains(':'),
            "path 必须相对且 / 分隔: {rel}"
        );
        assert_eq!(out["filename"], "My_Report.PNG", "filename 为展示名: {out}");
        assert_eq!(out["mime"], "image/png", "mime 取自附件行: {out}");
        assert_eq!(
            out["size"].as_u64(),
            Some(png.len() as u64),
            "size = 字节数: {out}"
        );
        assert_eq!(out["fileId"], ack.id, "fileId 回显: {out}");
        let abs = fx.root.join(rel);
        assert!(abs.is_file(), "应落盘: {}", abs.display());
        assert_eq!(
            std::fs::read(&abs).unwrap_or_else(|e| panic!("读副本: {e}")),
            png,
            "落盘字节应与附件原字节一致"
        );
        let note = out["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("/api/files") && note.contains("401"),
            "note 应明示沙盒勿请求 /api/files（无凭证）: {note}"
        );
        assert!(
            note.contains("path") && note.contains("不要") && note.contains("打印"),
            "note 应指路按 path 本地处理、勿打印字节: {note}"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 显式 path：相对子路径/段内消毒/带当前会话前缀剥离/空串回落默认名/同路径覆盖。
    async fn save_honors_explicit_path_and_default_fallback() {
        let fx = fixture().await;
        let a = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "a.txt", b"first-bytes".to_vec())
            .await
            .unwrap_or_else(|e| panic!("上传 a: {e}"));
        let b = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "b.txt", b"second-bytes".to_vec())
            .await
            .unwrap_or_else(|e| panic!("上传 b: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let sid = fx.session.to_string();

        // 相对子路径 + 段内空白消毒
        let out = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": a.id, "path": "input/my file.txt" }),
        )
        .await
        .unwrap_or_else(|e| panic!("显式 path 执行: {e}"));
        assert_eq!(
            out["path"],
            format!(".tool-results/{sid}/input/my_file.txt"),
            "显式子路径应落 .tool-results/{{sid}}/input/: {out}"
        );
        assert_eq!(out["filename"], "my_file.txt", "{out}");
        assert_eq!(
            std::fs::read(fx.root.join(out["path"].as_str().unwrap_or_default()))
                .unwrap_or_default(),
            b"first-bytes".to_vec()
        );

        // 带当前会话 .tool-results 前缀 → 剥前缀
        let out = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({
                "fileId": a.id,
                "path": format!(".tool-results/{sid}/sub/x.txt"),
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("前缀剥离执行: {e}"));
        assert_eq!(
            out["path"],
            format!(".tool-results/{sid}/sub/x.txt"),
            "{out}"
        );

        // 空串 path → 回落附件默认名（对象 key 末段）
        let out = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": a.id, "path": "  " }),
        )
        .await
        .unwrap_or_else(|e| panic!("空 path 回落执行: {e}"));
        assert_eq!(out["path"], format!(".tool-results/{sid}/a.txt"), "{out}");

        // 同路径覆盖（原子替换成新字节）
        let out = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": b.id, "path": "input/my file.txt" }),
        )
        .await
        .unwrap_or_else(|e| panic!("覆盖执行: {e}"));
        assert_eq!(
            std::fs::read(fx.root.join(out["path"].as_str().unwrap_or_default()))
                .unwrap_or_default(),
            b"second-bytes".to_vec(),
            "同路径应覆盖为后一次附件字节"
        );

        // L1 tool 层：Windows 保留设备名段（CONIN$/CLOCK$/COM¹）经消毒前缀 `_`
        // 仍落本会话目录内（不生成设备名条目）
        let out = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": a.id, "path": "conin$" }),
        )
        .await
        .unwrap_or_else(|e| panic!("保留设备名 path 应消毒后落盘: {e}"));
        assert_eq!(
            out["path"],
            format!(".tool-results/{sid}/_conin$"),
            "CONIN$ 段应消毒为 _conin$: {out}"
        );
        assert!(
            fx.root
                .join(out["path"].as_str().unwrap_or_default())
                .is_file(),
            "消毒后应落常规文件: {out}"
        );
        for (raw, expected) in [("CLOCK$.log", "_CLOCK$.log"), ("COM¹.png", "_COM¹.png")] {
            let out = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": a.id, "path": raw }),
            )
            .await
            .unwrap_or_else(|e| panic!("保留设备名 path {raw} 应消毒后落盘: {e}"));
            assert_eq!(
                out["path"],
                format!(".tool-results/{sid}/{expected}"),
                "保留设备名段消毒: {raw} → {expected}: {out}"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// O2/O6：上传文件名含 Windows 保留设备名形态 → 上传侧消毒（与工具侧单源）
    /// 已前置 `_`，工具默认文件名取展示名（`display_name` 保大小写）保持原样（不
    /// 双写 `__`——与显式 path 消毒结果同一形态；旧上传副本不处理设备名时这里
    /// 会得到未前置的裸设备名）。
    async fn save_default_name_keeps_device_name_neutralized_upload_key() {
        let fx = fixture().await;
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let sid = fx.session.to_string();
        for (upload_name, content, expected) in [
            ("CONIN$.txt", b"text-bytes".to_vec(), "_CONIN$.txt"),
            ("clock$.log", b"log-bytes".to_vec(), "_clock$.log"),
            ("COM¹.png", png_bytes(), "_COM¹.png"),
            ("CONOUT$", png_bytes(), "_CONOUT$.png"),
        ] {
            let ack = fx
                .artifacts
                .store(fx.tenant, fx.owner, None, upload_name, content)
                .await
                .unwrap_or_else(|e| panic!("上传 {upload_name}: {e}"));
            let out = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": ack.id }),
            )
            .await
            .unwrap_or_else(|e| panic!("{upload_name} 默认名保存: {e}"));
            assert_eq!(
                out["path"],
                format!(".tool-results/{sid}/{expected}"),
                "设备名上传文件默认落点名（单源消毒、无双前缀）: {upload_name} → {out}"
            );
            assert_eq!(out["filename"], expected, "{upload_name} → {out}");
            assert!(!expected.contains("__"), "不得出现双下划线前缀: {expected}");
            assert!(
                fx.root
                    .join(out["path"].as_str().unwrap_or_default())
                    .is_file(),
                "消毒后应落常规文件: {out}"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 授权（最低集核心）：他人附件与不存在 fileId → 相同错误码 + 相同文案（不
    /// 泄露存在性），零文件落盘；对照本人可读。
    async fn save_rejects_foreign_and_missing_attachments_without_writes() {
        let fx = fixture().await;
        let other = seed_other_user(&fx.db).await;
        let foreign = fx
            .artifacts
            .store(
                fx.tenant,
                other,
                None,
                "secret.txt",
                b"other-bytes".to_vec(),
            )
            .await
            .unwrap_or_else(|e| panic!("他人上传: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let foreign_err = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": foreign.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("他人附件应拒绝"));
        let missing_err = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": Uuid::now_v7().to_string() }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("不存在 fileId 应拒绝"));
        assert_eq!(
            foreign_err.code, "tool.attachment.unavailable",
            "他人附件错误码: {foreign_err}"
        );
        assert_eq!(
            missing_err.code, "tool.attachment.unavailable",
            "不存在附件错误码: {missing_err}"
        );
        assert_eq!(
            foreign_err.message, missing_err.message,
            "他人/不存在必须同一文案（不泄露存在性）"
        );
        assert!(
            !fx.base_dir().exists(),
            "拒绝路径不得落盘任何文件: {}",
            fx.base_dir().display()
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 缺 fileId / 非法 fileId：干净参数错误（不读不写）。
    async fn save_rejects_missing_or_malformed_file_id() {
        let fx = fixture().await;
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let missing = run(Arc::clone(&tool), fx.ctx(fx.owner), json!({}))
            .await
            .err()
            .unwrap_or_else(|| panic!("缺 fileId 应拒绝"));
        assert_eq!(
            missing.code, "tool.attachment.invalid_arguments",
            "{missing}"
        );
        assert!(
            missing.message.contains("fileId") && missing.message.contains("[附件 file"),
            "缺参文案应指认 [附件 file …] 来源: {missing}"
        );
        let malformed = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": "not-a-uuid" }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("非法 fileId 应拒绝"));
        assert_eq!(
            malformed.code, "tool.attachment.invalid_arguments",
            "{malformed}"
        );
        assert!(!fx.base_dir().exists(), "参数错误不得落盘");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 上限（O1 读前预检）：超 16MiB 附件拒绝（16MiB+1 仍在上传 20MB 上限内可合法
    /// 入库），零残留；行 size 正常但物理对象超限时由对象 HEAD 元信息预检拒（判别
    /// 「先整读后判长」旧形态——旧形态会先命中 digest 校验报 read_failed）；恰好
    /// 16MiB 仍放行。
    async fn save_rejects_oversize_without_partial_file() {
        let fx = fixture().await;
        let big = vec![0x5A_u8; SAVE_ATTACHMENT_MAX_BYTES + 1];
        let ack = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "big.bin", big)
            .await
            .unwrap_or_else(|e| panic!("大附件上传: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let err = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": ack.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("超限附件应拒绝"));
        assert_eq!(err.code, "tool.attachment.too_large", "{err}");
        assert!(
            err.message.contains("16MB"),
            "超限文案应明示 16MB 上限: {err}"
        );
        assert!(
            !fx.base_dir().exists(),
            "超限拒绝不得落盘任何（半截）文件: {}",
            fx.base_dir().display()
        );

        // O1：行 size 正常（4 字节）但物理对象被替换为 16MiB+1 → HEAD 元信息预检
        // 在整读前拒绝（旧「整读后 digest 校验」形态会先报 read_failed——本腿即
        // 读前预检的判别面），零落盘。
        let lying = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "lying.txt", b"tiny".to_vec())
            .await
            .unwrap_or_else(|e| panic!("上传 lying: {e}"));
        let lying_id = Uuid::parse_str(&lying.id).unwrap_or_else(|e| panic!("id 解析: {e}"));
        let lying_key = transcript::storage::normalize_key(&ArtifactService::object_key(
            fx.tenant,
            fx.owner,
            lying_id,
            "lying.txt",
        ))
        .unwrap_or_else(|e| panic!("key 归一: {e}"));
        let lying_disk = fx.dir.join("obj").join(&lying_key);
        std::fs::write(&lying_disk, vec![0x5A_u8; SAVE_ATTACHMENT_MAX_BYTES + 1])
            .unwrap_or_else(|e| panic!("覆写物理对象: {e}"));
        let err = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": lying.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("物理对象超限应拒绝"));
        assert_eq!(
            err.code, "tool.attachment.too_large",
            "HEAD 预检超限应报 too_large（非 digest/read_failed）: {err}"
        );
        assert!(
            err.message.contains("16MB")
                && err
                    .message
                    .contains(&(SAVE_ATTACHMENT_MAX_BYTES + 1).to_string()),
            "超限文案应含 16MB 与 HEAD 元信息尺寸: {err}"
        );
        assert!(
            !fx.base_dir().exists(),
            "HEAD 预检超限拒绝不得落盘任何文件: {}",
            fx.base_dir().display()
        );

        // 边界：恰好 16MiB 应允许
        let exact = vec![0x5A_u8; SAVE_ATTACHMENT_MAX_BYTES];
        let ok_ack = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "exact.bin", exact.clone())
            .await
            .unwrap_or_else(|e| panic!("边界附件上传: {e}"));
        let out = run(
            save_attachment_to_workspace_tool(fx.deps()),
            fx.ctx(fx.owner),
            json!({ "fileId": ok_ack.id }),
        )
        .await
        .unwrap_or_else(|e| panic!("恰好 16MiB 应允许: {e}"));
        assert_eq!(out["size"].as_u64(), Some(exact.len() as u64), "{out}");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 路径穿越/绝对路径/盘符/控制字符/其它会话目录/符号链接：全部拒绝且零越界写入。
    async fn save_rejects_traversal_and_symlink_paths() {
        let fx = fixture().await;
        let ack = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "safe.txt", b"payload".to_vec())
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        let mut bad_paths: Vec<String> = vec![
            "../escape.txt".to_string(),
            "..\\escape.txt".to_string(),
            "a/../../escape.txt".to_string(),
            "/abs-escape.txt".to_string(),
            "\\abs-escape.txt".to_string(),
            "C:/escape.txt".to_string(),
            "C:escape.txt".to_string(),
            "a//b.txt".to_string(),
            "dir/".to_string(),
            ".".to_string(),
            "..".to_string(),
            "a\u{0007}b.txt".to_string(),
            "...".to_string(),
            ".tool-results/other-session/escape.txt".to_string(),
            ".tool-results/".to_string(),
        ];
        // O6：超限 path（>128 字符段 / >8 层 / >255 总长）同样 invalid_path 拒绝
        bad_paths.push("a".repeat(129));
        bad_paths.push(
            (1..=9)
                .map(|i| format!("d{i}"))
                .collect::<Vec<_>>()
                .join("/"),
        );
        bad_paths.push(format!(
            "{}/{}/{}",
            "a".repeat(100),
            "b".repeat(100),
            "c".repeat(100)
        ));
        for bad in &bad_paths {
            let err = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": ack.id, "path": bad }),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("路径 {bad:?} 应拒绝"));
            assert_eq!(
                err.code, "tool.attachment.invalid_path",
                "路径 {bad:?} 错误码: {err}"
            );
        }
        // 越界目标均不存在（工作区根外/根内旁路）
        for escaped in [
            fx.dir.join("escape.txt"),
            fx.root.join("escape.txt"),
            fx.root.join("abs-escape.txt"),
            fx.root.join("a").join("b.txt"),
        ] {
            assert!(!escaped.exists(), "拒绝路径不得落盘: {}", escaped.display());
        }
        assert!(!fx.base_dir().exists(), "全部拒绝后会话目录不应存在");

        // 符号链接/目录联接逃逸（平台可建链才验）
        let base = fx.base_dir();
        std::fs::create_dir_all(&base).unwrap_or_else(|e| panic!("mkdir base: {e}"));
        let outside = fx.dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap_or_else(|e| panic!("mkdir outside: {e}"));
        let link = base.join("escape");
        let made = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&outside, &link).is_ok()
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_dir(&outside, &link).is_ok() || {
                    std::process::Command::new("cmd")
                        .arg("/C")
                        .arg("mklink")
                        .arg("/J")
                        .arg(&link)
                        .arg(&outside)
                        .output()
                        .is_ok_and(|o| o.status.success())
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                false
            }
        };
        if made {
            let err = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": ack.id, "path": "escape/escape.txt" }),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("符号链接/联接逃逸应拒绝"));
            assert_eq!(err.code, "tool.attachment.invalid_path", "{err}");
            assert!(
                !outside.join("escape.txt").exists(),
                "逃逸目标不得落盘: {}",
                outside.join("escape.txt").display()
            );
            // O6：末段本身已是目录链接/联接 → 同样拒绝（不走「目标路径是目录」的
            // 落盘语义，安全拒绝零写入）
            let err = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": ack.id, "path": "escape" }),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("末段为目录链接/联接应拒绝"));
            assert_eq!(err.code, "tool.attachment.invalid_path", "{err}");
        }
        // O6：末段本身是文件符号链接（平台可建链才验）——拒绝且不跟随链接改写
        // 宿主原文件
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"original").unwrap_or_else(|e| panic!("写 victim: {e}"));
        let file_link = base.join("leaf.txt");
        let made_file_link = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&victim, &file_link).is_ok()
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(&victim, &file_link).is_ok()
            }
            #[cfg(not(any(unix, windows)))]
            {
                false
            }
        };
        if made_file_link {
            let err = run(
                Arc::clone(&tool),
                fx.ctx(fx.owner),
                json!({ "fileId": ack.id, "path": "leaf.txt" }),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("末段为文件符号链接应拒绝"));
            assert_eq!(err.code, "tool.attachment.invalid_path", "{err}");
            assert_eq!(
                std::fs::read(&victim).unwrap_or_default(),
                b"original".to_vec(),
                "链接指向的宿主原文件不得被改写"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 无 root_resolver / 会话无 worktree → workspace_unavailable 干净错误（不落
    /// legacy 共享根、不落任何文件）。
    async fn save_reports_workspace_unavailable_without_resolver() {
        let fx = fixture().await;
        let ack = fx
            .artifacts
            .store(
                fx.tenant,
                fx.owner,
                None,
                "w.txt",
                b"workspace-missing".to_vec(),
            )
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        // ① 未注入解析器
        let deps_none = Arc::new(AttachmentToolDeps::new(
            Arc::clone(&fx.artifacts),
            fx.db.clone(),
        ));
        let err = run(
            save_attachment_to_workspace_tool(deps_none),
            fx.ctx(fx.owner),
            json!({ "fileId": ack.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("无解析器应报工作区不可用"));
        assert_eq!(err.code, "tool.attachment.workspace_unavailable", "{err}");
        // ② 解析器在场但会话无 worktree（root_for=None）
        let deps_no_wt = Arc::new(
            AttachmentToolDeps::new(Arc::clone(&fx.artifacts), fx.db.clone())
                .with_root_resolver(Arc::new(StubRootResolver(None))),
        );
        let err = run(
            save_attachment_to_workspace_tool(deps_no_wt),
            fx.ctx(fx.owner),
            json!({ "fileId": ack.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("无 worktree 应报工作区不可用"));
        assert_eq!(err.code, "tool.attachment.workspace_unavailable", "{err}");
        assert!(!fx.base_dir().exists(), "工作区不可用不得落盘");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// O2：消毒规则单源——上传侧 `ArtifactService::sanitize_filename` 与工具侧
    /// `sanitize_file_segment` 对同一输入逐字一致（含 B-3 L1 设备名清单）；空消毒
    /// 口径差异只在回落层（上传侧 "file"、工具侧 None 由调用方回落默认名）。
    #[test]
    fn sanitize_rules_single_source_matches_upload_side() {
        for raw in [
            "CON",
            "nul.txt",
            "com1",
            "lpt9.log",
            "conin$",
            "conin$.txt",
            "CONOUT$",
            "clock$",
            "clock$.log",
            "COM¹",
            "com².txt",
            "LPT³",
            "lpt¹.log",
            "console.txt",
            "com0",
            "clock",
            "conin",
            "my report.png",
            "a<b>c?.png",
            "截图 one.png",
            "photo.png",
            "....",
        ] {
            let upload = ArtifactService::sanitize_filename(raw);
            let tool = sanitize_file_segment(raw).unwrap_or_else(|| "file".into());
            assert_eq!(upload, tool, "消毒单源漂移：{raw:?}");
        }
        // 空/纯点：上传侧回落 "file"，工具侧 None（由调用方回落各自默认名）
        assert_eq!(ArtifactService::sanitize_filename(""), "file");
        assert_eq!(sanitize_file_segment(""), None);
        assert_eq!(ArtifactService::sanitize_filename("..."), "file");
        assert_eq!(sanitize_file_segment("..."), None);
    }

    /// 默认文件名：无扩展名时按 mime 补后缀，消毒为空时回落 `attachment-{id}`。
    #[test]
    fn default_file_name_appends_mime_ext_only_when_missing() {
        let id = Uuid::now_v7();
        assert_eq!(default_file_name("blob", &id, "image/png"), "blob.png");
        assert_eq!(default_file_name("a.txt", &id, "text/plain"), "a.txt");
        assert_eq!(
            default_file_name("data", &id, "application/pdf"),
            "data.pdf"
        );
        assert_eq!(
            default_file_name("", &id, "application/octet-stream"),
            format!("attachment-{id}.bin")
        );
        assert_eq!(
            default_file_name("...", &id, "image/jpeg"),
            format!("attachment-{id}.jpg")
        );
        assert_eq!(default_file_name("con", &id, "image/png"), "_con.png");
    }

    /// 三元组自洽：会话行不存在 / 不属于当前租户 / 属主≠ctx.user → invalid_context
    /// 干净拒绝，零读取零写入（不泄露附件存在性）。③ 为 L3 判别腿：旧码在
    /// ctx.user=他用户、附件属主=该用户时会放行并落盘到他人会话 worktree（真红
    /// ——session_can_write=false 但 requester==附件属主分支命中）；补属主校验后拒。
    async fn save_rejects_invalid_session_context() {
        let fx = fixture().await;
        let ack = fx
            .artifacts
            .store(fx.tenant, fx.owner, None, "ctx.txt", b"ctx-bytes".to_vec())
            .await
            .unwrap_or_else(|e| panic!("上传: {e}"));
        let tool = save_attachment_to_workspace_tool(fx.deps());
        // ① 会话行不存在（ctx.session 为随机 UUID）
        let missing_session: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: fx.tenant.to_string(),
            user: fx.owner.to_string(),
            session: Uuid::now_v7().to_string(),
        });
        let err = run(
            Arc::clone(&tool),
            missing_session,
            json!({ "fileId": ack.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("会话不存在应拒绝"));
        assert_eq!(err.code, "tool.attachment.invalid_context", "{err}");
        // ② 会话存在但租户不匹配（ctx.tenant 为另一租户）
        let wrong_tenant: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: Uuid::now_v7().to_string(),
            user: fx.owner.to_string(),
            session: fx.session.to_string(),
        });
        let err = run(Arc::clone(&tool), wrong_tenant, json!({ "fileId": ack.id }))
            .await
            .err()
            .unwrap_or_else(|| panic!("跨租户会话上下文应拒绝"));
        assert_eq!(err.code, "tool.attachment.invalid_context", "{err}");
        // ③ L3：会话属主不符（ctx.user = 另一用户，附件属主 = 该用户）→ 拒绝且
        //    零落盘（旧码会经 requester==附件属主分支放行，写入 fx.session 的
        //    worktree——本腿即判别面）
        let other = seed_other_user(&fx.db).await;
        let other_ack = fx
            .artifacts
            .store(
                fx.tenant,
                other,
                None,
                "other-ctx.txt",
                b"other-bytes".to_vec(),
            )
            .await
            .unwrap_or_else(|e| panic!("他人上传: {e}"));
        let non_owner: StdArc<dyn ToolContext> = StdArc::new(TestToolCtx {
            app: fx.tenant.to_string(),
            user: other.to_string(),
            session: fx.session.to_string(),
        });
        let err = run(
            Arc::clone(&tool),
            non_owner,
            json!({ "fileId": other_ack.id }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("会话属主不符应拒绝（不得把他人附件写入会话 worktree）"));
        assert_eq!(err.code, "tool.attachment.invalid_context", "{err}");
        assert!(
            err.message.contains("属主"),
            "属主不符文案应与 invalid_context 同口径并指明原因: {err}"
        );
        assert!(
            !fx.base_dir().exists(),
            "属主不符拒绝不得落盘: {}",
            fx.base_dir().display()
        );
        // ④ path 非字符串 → invalid_path（不读不写）
        let err = run(
            Arc::clone(&tool),
            fx.ctx(fx.owner),
            json!({ "fileId": ack.id, "path": 123 }),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("非字符串 path 应拒绝"));
        assert_eq!(err.code, "tool.attachment.invalid_path", "{err}");
        assert!(!fx.base_dir().exists(), "拒绝路径不得落盘");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 声明面锁：parameters schema（fileId 必填 / path 可选）+ description 指引
    /// （何时用/先调本工具拿 path/勿打印字节/勿走 /api/files/16MB 上限）。
    async fn save_tool_declares_schema_and_guidance() {
        let fx = fixture().await;
        let tool = save_attachment_to_workspace_tool(fx.deps());
        assert_eq!(tool.name(), "save_attachment_to_workspace");
        let s = tool
            .parameters_schema()
            .unwrap_or_else(|| panic!("应有参数 schema"));
        assert!(
            s["properties"]["fileId"].is_object(),
            "schema 应声明 fileId: {s}"
        );
        assert!(
            s["properties"]["path"].is_object(),
            "schema 应声明 path（可选）: {s}"
        );
        assert!(
            s["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "fileId")),
            "fileId 必填: {s}"
        );
        assert!(
            !s["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "path")),
            "path 可选（非必填）: {s}"
        );
        let desc = tool.description();
        for needle in [
            ".tool-results",
            "/api/files",
            "401",
            "16MB",
            "fileId",
            "path",
        ] {
            assert!(
                desc.contains(needle),
                "description 应含「{needle}」: {desc}"
            );
        }
        assert!(
            desc.contains("do not print") && desc.contains("shell"),
            "description 应写明沙盒本地处理（先拿 path 再在 shell 读、勿打印字节）: {desc}"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
