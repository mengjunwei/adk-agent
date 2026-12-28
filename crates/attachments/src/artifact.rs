//! 出站产物域：上传落对象存储（key 规范 uploads/{tenant}/{user}/…）、mime sniff、
//! 20MB 上限、归属校验代理读（§4.1 上传行、§6.1 mime sniff + 大小限制）、
//! 行+对象硬删（用户面 [`ArtifactService::delete_checked`] 门控删除——删除语义
//! 见方法文档：被会话引用的附件允许删，会话侧历史卡面静默降级）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 框架标准件适配桥（item 150）：`adk_artifact::ArtifactService` trait 出口——
/// 键/版本/权限/Part 映射口径见模块文档与蓝图 §10。
pub mod adk_adapter;

pub const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

pub struct ArtifactService {
    storage: transcript::storage::ObjectStorage,
    db: db_core::Database,
}

impl ArtifactService {
    pub fn new(storage: transcript::storage::ObjectStorage, db: db_core::Database) -> Self {
        Self { storage, db }
    }

    /// magic bytes 嗅探（不信任客户端 Content-Type，§6.1）。
    pub fn sniff_mime(data: &[u8]) -> &'static str {
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if data.starts_with(b"\xFF\xD8\xFF") {
            "image/jpeg"
        } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            "image/gif"
        } else if data.starts_with(b"RIFF") && data.len() > 12 && &data[8..12] == b"WEBP" {
            "image/webp"
        } else if data.starts_with(b"%PDF-") {
            "application/pdf"
        } else if data.starts_with(b"PK\x03\x04") {
            "application/zip" // docx/xlsx 家族统一 zip 容器
        } else {
            "application/octet-stream"
        }
    }

    /// 文件名安全化：路径分隔/控制字符/空白折叠为 '_'，保留中日韩 Unicode；空名给默认值。
    /// （空白折叠是 key 卫生的硬约束——transcript::storage::normalize_key 只做小写化与穿越拦截，
    /// 不清洗空格；含空格 key 在 URL/代理链路上易碎，测试以"不含空白"锁此语义。）
    pub fn sanitize_filename(name: &str) -> String {
        let cleaned: String = name
            .chars()
            .map(|c| {
                if c.is_control()
                    || c.is_whitespace()
                    || c == '/'
                    || c == '\\'
                    || c == ':'
                    || c == '*'
                    || c == '?'
                    || c == '"'
                    || c == '<'
                    || c == '>'
                    || c == '|'
                {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let trimmed = cleaned.trim().trim_matches('.');
        if trimmed.is_empty() {
            "file".into()
        } else {
            trimmed.chars().take(128).collect()
        }
    }

    /// 对象 key 规范：uploads/{tenant}/{user}/{attachmentId}/{safeName}。
    pub fn object_key(tenant_id: Uuid, user_id: Uuid, id: Uuid, filename: &str) -> String {
        format!(
            "uploads/{tenant_id}/{user_id}/{id}/{}",
            Self::sanitize_filename(filename)
        )
    }

    /// 1 image / 2 doc / 3 file（attachments.kind 语义，§2.2）。
    /// `text/` 分支为预留：当前 mime 只出自 sniff_mime（兜底 octet-stream）不可达，
    /// 保留以支持未来文本类嗅探接入。
    fn kind_of(mime: &str) -> i16 {
        if mime.starts_with("image/") {
            1
        } else if mime == "application/pdf"
            || mime == "application/zip"
            || mime.starts_with("text/")
        {
            2
        } else {
            3
        }
    }

    /// 上传落储：20MB 上限 → sniff → 对象写入 → attachments 行（sha256 digest 落库）。
    /// 超限以 `ObjectStore` 变体承载消息——4501 精确分段归 http-api::error_map 对上传
    /// 端点的局部改判（ARTIFACT_TOO_LARGE + HTTP 413，Task 11），域 crate 不做字符串分段。
    pub async fn store(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Option<Uuid>,
        filename: &str,
        data: Vec<u8>,
    ) -> AppResult<wire::dto::UploadAck> {
        if data.len() > MAX_UPLOAD_BYTES {
            return Err(AppError::ObjectStore("上传超过 20MB 上限".into()));
        }
        let mime = Self::sniff_mime(&data);
        let id = Uuid::now_v7();
        let key = Self::object_key(tenant_id, owner_user_id, id, filename);
        self.storage.put(&key, &data).await?;
        let digest: [u8; 32] = Sha256::digest(&data).into();
        // 落库 key 与物理存储同形：transcript::storage::normalize_key 会小写化/清洗，
        // GC scan_orphans 按物理 key 对照本列过滤孤儿，形态不一致会误删有引用对象
        let normalized_key = transcript::storage::normalize_key(&key)?;
        db_entities::attachments::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            session_id: Set(session_id), // FK ON DELETE SET NULL：会话 purge 后归属解除（§2.2）
            kind: Set(Self::kind_of(mime)),
            mime: Set(mime.into()),
            size: Set(data.len() as i64),
            object_key: Set(normalized_key),
            digest: Set(digest.to_vec()),
            created_at: Set(now_utc()),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        Ok(wire::dto::UploadAck {
            id: id.to_string(),
            kind: i32::from(Self::kind_of(mime)),
            mime: mime.into(),
            size: data.len() as i64,
            digest: hex::encode(digest),
        })
    }

    /// 归属校验代理读：属主或管理员；读路径按 digest 校验（§3.4 残余风险兜底）。
    /// 读附件（组织基座 Task 4.1 用户全局化：attachments 行自携租户归属，id 全局
    /// 唯一寻址——租户过滤移除；属主或平台管理员放行不变）。
    pub async fn read(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
    ) -> AppResult<(Vec<u8>, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if m.owner_user_id != requester && !is_platform_admin {
            return Err(AppError::Forbidden);
        }
        let bytes = self.storage.get(&m.object_key).await?.to_vec(); // ObjectStorage::get 返回 Bytes
        if Sha256::digest(&bytes)[..] != m.digest[..] {
            return Err(AppError::ObjectStore("对象摘要不一致（9102 路径）".into()));
        }
        Ok((bytes, m.mime))
    }

    /// 会话代操作读（item 186 期B D5 处置——**选择修复**，理由见下）：协作者对
    /// 可写会话发起 run/steer 时，读**会话属主上传**的附件不再 403。
    ///
    /// 授权语义：`requester` 对该会话有写权（can_write——编辑者/属主/平台管理员，
    /// 与 POST /run 同一判定，调用方传入）且附件属主 == 会话属主 → 放行。定夺
    /// 理由（对照登记的另一个选项「仅文档化不修」）：协作场景的图片会话是真实
    /// 用例（编辑者代属主跑「看这张图」），403 断链是功能缺陷非安全边界——附件
    /// 已在会话上下文中被消费（run 的 user turn 里携带），读权跟随会话写权是
    /// 最小授权扩展；跨会话/跨属主任意读仍然拒绝（attachment owner ≠ session
    /// owner 一律 403，不给 id 枚举任何放大面）。删除/管理面（[`Self::delete`]
    /// / [`Self::delete_checked`]）**不**受此扩展影响——代操作读是消费权，不是
    /// 所有权。
    pub async fn read_in_session(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
        session_owner_user_id: Uuid,
        session_can_write: bool,
    ) -> AppResult<(Vec<u8>, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let authorized = m.owner_user_id == requester
            || is_platform_admin
            || (session_can_write && m.owner_user_id == session_owner_user_id);
        if !authorized {
            return Err(AppError::Forbidden);
        }
        let bytes = self.storage.get(&m.object_key).await?.to_vec();
        if Sha256::digest(&bytes)[..] != m.digest[..] {
            return Err(AppError::ObjectStore("对象摘要不一致（9102 路径）".into()));
        }
        Ok((bytes, m.mime))
    }

    /// 删除（硬删纪律）：先删行后删对象。**行 = 删除事实的唯一事实源**——行删
    /// 成功后对象删除失败不回滚不让请求失败（`tracing::warn` 落 key 留痕）：残留
    /// 孤儿对象由 GC scan_orphans/purge 兜底回收（attachments 行已消失，对象 key
    /// 不再入 GC 引用过滤集；GC 驱动接线前按 warn 日志人工处置）。反序则残留悬
    /// 挂行——读报 9102 而 GC 管不到行，故行必先删。受信内部原语（主体擦除适配
    /// 桥 delete_user 调用——按 user_rows 属主过滤行集逐行删，无归属门控）；用户
    /// 面 HTTP 入口走 [`Self::delete_checked`]（自带门控）。
    pub async fn delete(&self, tenant_id: Uuid, attachment_id: Uuid) -> AppResult<()> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        db_entities::attachments::Entity::delete_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .exec(self.db.conn())
            .await
            .map_err(db_err)?;
        if let Err(error) = self.storage.delete(&m.object_key).await {
            tracing::warn!(
                error = %error,
                key = %m.object_key,
                "附件对象删除失败（行已删，孤儿对象残留——GC scan_orphans 兜底口径）"
            );
        }
        Ok(())
    }

    /// 用户面删除（HTTP DELETE /api/files/{id} 唯一入口）：归属门控与读路径
    /// （[`Self::read`]）同款——属主 ∨ 平台管理员放行，非属主非管理员 403
    /// （Forbidden；与 read 同口径：UUIDv7 id 不可枚举，403 不构成新探测面），
    /// 行不存在/已删 404（NotFound——幂等重删同形防探测）。租户不设路径参数
    /// （attachments 行用户全局寻址，read 同款）——行自携 tenant_id 传入
    /// [`Self::delete`] 的租户过滤。
    ///
    /// **删除语义（被会话引用的附件）**：允许删，不查引用不拒删——FK ON DELETE
    /// SET NULL 已兜会话 purge 归属解除；拒删+引用清单需扫 transcript 事件 meta
    /// JSON（脆弱且让误传文件不可清理，与本端点的残留清理初衷相悖）；会话侧
    /// 降级可接受：历史 ARTIFACT 卡面静默回落纯展示（前端 ArtifactCard 拉取
    /// 404 不渲染预览/下载，元信息锚仍在）。两次 find_by_id（门控 + delete 内
    /// 复核）并发重删窗口下第二次 404——语义仍自洽（行已消失即删除成功事实）。
    pub async fn delete_checked(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
    ) -> AppResult<()> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if m.owner_user_id != requester && !is_platform_admin {
            return Err(AppError::Forbidden);
        }
        self.delete(m.tenant_id, attachment_id).await
    }
}

impl ArtifactService {
    /// 工具工作区产物抄送（后端联动批 4，产物桥挂点）：write_file/edit_file 成功
    /// 响应的 `path`（工作区相对路径）→ root 拼接读文件 → 走 [`ArtifactService::store`]
    /// 全链（20MB 上限/magic sniff/sanitize/attachments 行 + digest）。返回
    /// `UploadAck`（fileId 供前端直连 `/api/files/{id}` 读取端点）。
    ///
    /// 失败语义交调用方：路径越界（`..` 逃逸/绝对路径——产物抄送不得成为工作区外
    /// 的任意文件读通道）/文件不可读 → Err（旁路 warn 不阻断工具执行——抄送是
    /// 附加物，工具卡 diff/输出仍承载内容）；超 [`MAX_UPLOAD_BYTES`] 同上限错误。
    pub async fn capture_workspace_file(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Option<Uuid>,
        workspace_root: &std::path::Path,
        rel_path: &str,
    ) -> AppResult<wire::dto::UploadAck> {
        let rel = std::path::Path::new(rel_path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::Invalid(format!(
                "artifact capture: path escapes workspace root: {rel_path}"
            )));
        }
        let full = workspace_root.join(rel);
        let bytes = tokio::fs::read(&full).await.map_err(|e| {
            AppError::Invalid(format!(
                "artifact capture: read {} failed: {e}",
                full.display()
            ))
        })?;
        // 文件名取路径末段（uploads key 的 sanitize 段；空名由 store 兜底 "file"）
        let filename = rel
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        self.store(tenant_id, owner_user_id, session_id, &filename, bytes)
            .await
    }
}

/// 产物桥上下文（后端联动批 4，[`ArtifactService::bridge_tool_response`] 入参
/// 聚合——两装配点构造同一形态，签名收敛参数计数）。
#[derive(Debug, Clone)]
pub struct ToolArtifactCtx {
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid,
    /// 产物归属会话（attachments.session_id 可空——无会话语境 None）
    pub session_id: Option<Uuid>,
    pub workspace_root: std::path::PathBuf,
}

impl ArtifactService {
    /// 工具响应产物桥（后端联动批 4，两装配点共享单一逻辑——attended 链 BusSink
    /// 与无人值守轮 forwarder 同源防漂移）：判定 write_file/edit_file 的成功响应
    /// （带 path 字段——工具响应批 4 扩展）→ [`ArtifactService::capture_workspace_file`]
    /// 抄送 → 产出（SSE `ArtifactCreated` 事件 + transcript `artifact` 落库行）。
    /// None = 非写文件工具 / 失败响应 / 无 path / 抄送失败（旁路 warn 由调用方记）。
    pub async fn bridge_tool_response(
        &self,
        ctx: &ToolArtifactCtx,
        tool: &str,
        is_error: bool,
        response: &serde_json::Value,
    ) -> Option<(wire::SseEvent, transcript::NewSessionEvent)> {
        if is_error || !matches!(tool, "write_file" | "edit_file") {
            return None;
        }
        let rel = response.get("path").and_then(|v| v.as_str())?;
        if rel.is_empty() {
            return None;
        }
        let ack = match self
            .capture_workspace_file(
                ctx.tenant_id,
                ctx.owner_user_id,
                ctx.session_id,
                ctx.workspace_root.as_path(),
                rel,
            )
            .await
        {
            Ok(ack) => ack,
            Err(error) => {
                tracing::warn!(error = %error, path = %rel, "产物抄送失败（旁路——工具卡 diff/输出仍承载内容）");
                return None;
            }
        };
        tracing::info!(file_id = %ack.id, path = %rel, "产物已抄送对象存储");
        let event = wire::SseEvent::ArtifactCreated {
            object_key: String::new(),
            digest: ack.digest.clone(),
            filename: filename_of(rel).to_string(),
            mime: ack.mime.clone(),
            size: u64::try_from(ack.size).unwrap_or_default(),
            file_id: ack.id.clone(),
        };
        let row = transcript::NewSessionEvent {
            kind: transcript::EventKind::ARTIFACT,
            role: Some(transcript::EventRole::SYSTEM),
            agent_path: String::new(),
            text: Some(filename_of(rel).to_string()),
            content_ref: None,
            content_digest: None,
            meta: Some(serde_json::json!({
                "fileId": ack.id,
                "digest": ack.digest,
                "mime": ack.mime,
                "size": ack.size,
                "path": rel,
            })),
            input_tokens: None,
            output_tokens: None,
        };
        Some((event, row))
    }
}

/// 路径末段文件名（sanitize 前的展示名——路径分隔统一 '/' 处理；空回落 "file"）。
fn filename_of(rel: &str) -> &str {
    let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    if name.is_empty() { "file" } else { name }
}
