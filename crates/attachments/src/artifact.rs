//! 出站产物域：上传落对象存储（key 规范 uploads/{tenant}/{user}/…）、mime sniff、
//! 20MB 上限、归属校验代理读（§4.1 上传行、§6.1 mime sniff + 大小限制）、
//! 行+对象硬删（用户面 [`ArtifactService::delete_checked`] 门控删除——删除语义
//! 见方法文档：被会话引用的附件允许删，会话侧历史卡面静默降级）。
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 框架标准件适配桥（item 150）：`adk_artifact::ArtifactService` trait 出口——
/// 键/版本/权限/Part 映射口径见模块文档与蓝图 §10。
pub mod adk_adapter;

pub const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

// ---- 来源类型（origin，item 316 G7；迁移 m20270101_000001 `attachments.origin`） ----

/// 存量行（迁移 DEFAULT）。
pub const ORIGIN_UNKNOWN: i16 = 0;
/// HTTP 上传（uploads 路由）。
pub const ORIGIN_UPLOAD: i16 = 1;
/// vision 编辑产物（`store_edited`）。
pub const ORIGIN_VISION_ARTIFACT: i16 = 2;
/// 工作区产物抄送（write/edit 产物桥 `capture_workspace_file`）。
pub const ORIGIN_WORKSPACE_ARTIFACT: i16 = 3;
/// 框架适配桥 save（`adk_adapter`）。
pub const ORIGIN_FRAMEWORK_ARTIFACT: i16 = 4;

/// 附件→会话关联反查的 event kind 扫描面单源（item 316 G2-b）：
/// `session_ids_of_row` 与 S1/S2 候选扫描共用同一常量——判据单源，防枚举面与
/// 放行面漂移。G2 起 = MESSAGE ∪ STEER（steer 附件与 run 附件同权）。
pub const ANCHOR_SCAN_KINDS: [i16; 2] =
    [transcript::EventKind::MESSAGE, transcript::EventKind::STEER];

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// 有界读取结果（item 282 B-3 评审 O1；见
/// [`ArtifactService::read_in_session_with_filename_bounded`]）。
#[derive(Debug)]
pub enum BoundedAttachment {
    /// 放行并已整读：`bytes` 直接取自对象存储（零 `Vec` 复制）。
    Read {
        bytes: Bytes,
        mime: String,
        filename: String,
    },
    /// 超限拒绝（整读前按行 size / 对象 HEAD 元信息拒绝，零整读零落盘）。
    TooLarge { size: u64 },
}

/// 读路径 digest 校验（对象内容与 attachments 行 digest 不符 → 9102 口径）。
fn verify_digest(m: &db_entities::attachments::Model, bytes: &[u8]) -> AppResult<()> {
    if Sha256::digest(bytes)[..] != m.digest[..] {
        return Err(AppError::ObjectStore("对象摘要不一致（9102 路径）".into()));
    }
    Ok(())
}

/// 对象 key 末段展示名（空段回落 `"file"`）。
fn filename_of_object_key(object_key: &str) -> String {
    object_key
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("file")
        .to_string()
}

/// 展示名单源（item 316 G7 D-316-10）：`display_name` 非空优先（上传时 sanitize
/// 后保大小写），否则回落对象 key 末段（存量/未回填行）。读路径
/// Content-Disposition 与 S1/S2 列表 DTO 共用本函数——展示名与下载名一致。
pub fn display_name_of(m: &db_entities::attachments::Model) -> String {
    m.display_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| filename_of_object_key(&m.object_key))
}

/// 会话可读判定回调（item 282 G6 协作者读）：入参 = 附件归属会话 id，返回该
/// 请求者是否可读该会话。由 http-api 注入既有会话读权限单源（`context::
/// load_session_ctx(...).can_read()`）——attachments 域不复制会话权限规则（域间
/// 依赖只能向下，授权判定必须单一事实源）。BoxFuture 形态使本域无需依赖
/// `futures` crate 且可跨 dyn 传递。
pub type SessionReadCheck =
    dyn Fn(Uuid) -> Pin<Box<dyn Future<Output = AppResult<bool>> + Send>> + Send + Sync;

/// session_events codec 行 meta 是否带该附件的可信锚（executor 期B B2 注锚形态：
/// USER MESSAGE 行 `meta.parts[]` 里 InlineData 的 `annotations.fileId`）——
/// 只认带 `mime_type`+`data` 的 InlineData 形态且 fileId 精确全等（非子串）；
/// 缺锚/畸形 JSON 一律 false。
fn meta_anchors_attachment(meta: &serde_json::Value, id_str: &str) -> bool {
    meta.get("parts")
        .and_then(|v| v.as_array())
        .is_some_and(|parts| {
            parts.iter().any(|p| {
                p.get("mime_type").is_some()
                    && p.get("data").is_some()
                    && p.get("annotations")
                        .and_then(|a| a.get("fileId"))
                        .and_then(|v| v.as_str())
                        == Some(id_str)
            })
        })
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
    ///
    /// 消毒规则单源（B-3 评审 O2）：实现 = `util::filename::sanitize_file_segment`
    /// （与 server-core 工具落盘段消毒共用同一实现）——Windows 保留设备名
    /// （`CON`/`PRN`/`AUX`/`NUL`/`COM1-9`/`LPT1-9`/`CONIN$`/`CONOUT$`/`CLOCK$` 及
    /// 上标数字形态）统一前置 `_`，消除旧时上传侧副本缺失设备名处理的漂移（B-3 L1）。
    /// 消毒后为空回落默认名 `"file"`（对象 key 不得空段）。
    pub fn sanitize_filename(name: &str) -> String {
        util::filename::sanitize_file_segment(name).unwrap_or_else(|| "file".into())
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
    ///
    /// 薄包装（item 316 G7）：等价 `store_with_origin(ORIGIN_UPLOAD, None, …)`——
    /// 既有测试/调用面零破坏；四个真实写点切 [`Self::store_with_origin`] 显式写
    /// origin/team_id（B-3）。
    pub async fn store(
        &self,
        tenant_id: Uuid,
        owner_user_id: Uuid,
        session_id: Option<Uuid>,
        filename: &str,
        data: Vec<u8>,
    ) -> AppResult<wire::dto::UploadAck> {
        self.store_with_origin(
            ORIGIN_UPLOAD,
            None,
            tenant_id,
            owner_user_id,
            session_id,
            filename,
            data,
        )
        .await
    }

    /// 上传落储全参数形态（item 316 G7 B-2）：额外写 `origin`（[`ORIGIN_*`] 常量）、
    /// `team_id`（资产归属团队；无会话语境的上传行由路由写 `ctx.team_id`）、
    /// `display_name`（`sanitize_filename` 后原名，保大小写——展示名与下载名同源）。
    /// 其余口径（20MB 上限/sniff/对象 key/digest/kind）与 [`Self::store`] 完全一致。
    #[allow(clippy::too_many_arguments)] // 设计定稿签名（origin/team_id + 既有 store 参数面）
    pub async fn store_with_origin(
        &self,
        origin: i16,
        team_id: Option<Uuid>,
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
            origin: Set(origin),
            display_name: Set(Some(Self::sanitize_filename(filename))),
            team_id: Set(team_id),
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
    /// 唯一寻址——租户过滤移除；属主或平台管理员放行不变）。带出展示名变体
    /// [`Self::read_with_filename`]（G5 Content-Disposition——对象 key 末段即
    /// store-sanitize 后的展示名），本方法为其丢名薄包装（判定/校验单源）。
    pub async fn read(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
    ) -> AppResult<(Vec<u8>, String)> {
        let (bytes, mime, _) = self
            .read_with_filename(requester, is_platform_admin, attachment_id)
            .await?;
        Ok((bytes, mime))
    }

    /// [`Self::read`] 带展示名变体（G5）：返回（字节，mime，文件名）——文件名取
    /// 对象 key 末段（store 时 sanitize_filename 形态：空白/控制字符/路径分隔
    /// 已清洗，中日韩保留；引号/分号不在场，响应头值安全）。
    pub async fn read_with_filename(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
    ) -> AppResult<(Vec<u8>, String, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if m.owner_user_id != requester && !is_platform_admin {
            return Err(AppError::Forbidden);
        }
        self.read_bytes_with_filename(&m).await
    }

    /// 协作者可读代理读（item 282 G6：HTTP `GET /api/files/{id}` 授权扩展）：
    /// 属主/平台管理员直读（零额外判定，与 [`Self::read_with_filename`] 同路）；
    /// 其余请求者仅当其为「该附件所属会话的可读者」时放行。
    ///
    /// 授权语义（安全边界）：**只**扩到附件归属会话的可读者——归属会话集由
    /// [`Self::session_ids_of_row`] 按既有 schema 解析（session_id 直取 ∨
    /// session_events codec 行可信锚反查），每个候选会话的可读判定由调用方注入
    /// 的 [`SessionReadCheck`] 完成（单源 = http-api `context::load_session_ctx`
    /// 的 `SessionCtx::can_read`——与会话读端点完全同权，本层不复制任何会话权限
    /// 规则，也不弱化为「同团队成员」等近似判定）。无归属会话的孤儿附件（如未
    /// 被任何会话消费过的 HTTP 上传）归属会话集为空 → 维持属主/管理员 403。
    /// 删除/管理面（[`Self::delete_checked`] / [`Self::delete`]）**不**受此扩展
    /// 影响——这是消费读权，不是所有权。
    pub async fn read_with_filename_for_session_reader(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
        is_session_readable: &SessionReadCheck,
    ) -> AppResult<(Vec<u8>, String, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        self.authorize_session_reader(requester, is_platform_admin, &m, is_session_readable)
            .await?;
        self.read_bytes_with_filename(&m).await
    }

    /// G6 协作者读授权判定单源（item 316 G7 B-2 抽取）：`read_with_filename_for_session_reader`
    /// 与 S1/S2 列表逐行可读判定共用同一内部实现——
    /// `属主 ∨ 平台管理员 ∨ ∃ sid ∈ session_ids_of_row(m): is_session_readable(sid)`。
    /// 非属主非管理员且无任何可读归属会话 → `Forbidden`（DB 错误上抛）。
    async fn authorize_session_reader(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        m: &db_entities::attachments::Model,
        is_session_readable: &SessionReadCheck,
    ) -> AppResult<()> {
        if m.owner_user_id == requester || is_platform_admin {
            return Ok(());
        }
        for sid in self.session_ids_of_row(m).await? {
            if is_session_readable(sid).await? {
                return Ok(());
            }
        }
        Err(AppError::Forbidden)
    }

    /// 逐行可读判定公开入口（item 316 G7 B-2；S1 协作臂 Arm C 与 S2 候选过滤的
    /// 唯一读权入口）：与 `read_with_filename_for_session_reader` 经
    /// [`Self::authorize_session_reader`] 同源等价——`Forbidden` 归一为
    /// `Ok(false)`，其余错误（DB/回调）继续上抛。调用方须先取得附件行
    /// （`db_entities::attachments::Model`）。
    pub async fn is_readable_by(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        m: &db_entities::attachments::Model,
        is_session_readable: &SessionReadCheck,
    ) -> AppResult<bool> {
        match self
            .authorize_session_reader(requester, is_platform_admin, m, is_session_readable)
            .await
        {
            Ok(()) => Ok(true),
            Err(AppError::Forbidden) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// 协作臂关联判定（item 316 G7；S1 Arm C 的本人非 OwnArm 行用）：
    /// `∃ sid ∈ session_ids_of_row(m)：is_session_readable(sid)`——与
    /// [`Self::authorize_session_reader`] 的协作者分支同源，但**不含**「属主/平台
    /// 管理员直通」短路。S1 可见性 = OwnArm ∪ CollabArm（addendum §1.1）：属主但
    /// `tenant ∉ aliveMemberTenants`（离队/死租户）的行只有命中可读归属会话
    /// （CollabArm）才列——死租户锚的 `session_ids_of_row` 只在附件租户内反查，
    /// 无活租户 R 会话 → false（不列，与 addendum §1.6 方向二一致）。
    pub async fn is_associated_with_readable_session(
        &self,
        m: &db_entities::attachments::Model,
        is_session_readable: &SessionReadCheck,
    ) -> AppResult<bool> {
        for sid in self.session_ids_of_row(m).await? {
            if is_session_readable(sid).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 读字节 + digest 校验 + 展示名（`read` 家族共用的无授权门控内层——
    /// 调用方必须已完成归属/会话可读判定）。
    async fn read_bytes_with_filename(
        &self,
        m: &db_entities::attachments::Model,
    ) -> AppResult<(Vec<u8>, String, String)> {
        let bytes = self.storage.get(&m.object_key).await?; // ObjectStorage::get 返回 Bytes
        verify_digest(m, &bytes)?;
        Ok((bytes.to_vec(), m.mime.clone(), display_name_of(m)))
    }

    /// 有界读取内层（B-3 评审 O1，调用方已过授权门控）：
    /// ① 行记录 `size` 预检（零 I/O 快拒——行是 store 时写入的大小事实）；
    /// ② 对象存储 HEAD 元信息二次预检（[`ObjectStorage::get_bounded`]，兜底行值
    ///    陈旧/失真）：**超限零整读**直接返回 [`BoundedAttachment::TooLarge`]；
    /// ③ 放行后整读并返回对象存储 `Bytes`（零 `Vec` 复制）+ digest 校验 + 展示名。
    async fn read_bytes_with_filename_bounded(
        &self,
        m: &db_entities::attachments::Model,
        max_bytes: usize,
    ) -> AppResult<BoundedAttachment> {
        let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        let row_size = u64::try_from(m.size).unwrap_or(0);
        if row_size > limit {
            return Ok(BoundedAttachment::TooLarge { size: row_size });
        }
        let bytes = match self.storage.get_bounded(&m.object_key, max_bytes).await? {
            transcript::storage::BoundedObject::Bytes(bytes) => bytes,
            transcript::storage::BoundedObject::TooLarge(size) => {
                return Ok(BoundedAttachment::TooLarge { size });
            }
        };
        verify_digest(m, &bytes)?;
        Ok(BoundedAttachment::Read {
            bytes,
            mime: m.mime.clone(),
            filename: display_name_of(m),
        })
    }

    /// 附件→归属会话集（G6 协作者读授权关系面单源）：按既有 schema 两级取。
    ///
    /// 1. `attachments.session_id` 非空 → 直取：工具产物（`store_edited`）与
    ///    工作区产物抄送（`capture_workspace_file`）及框架适配桥会话作用域保存
    ///    均落运行会话；
    /// 2. NULL → HTTP 上传行（uploads 路由 `store(…, None, …)`：上传先于会话
    ///    语境、行落库后无回填）。按 session_events 的 **codec 行可信锚** 反查：
    ///    USER 的 MESSAGE ∨ STEER 行（[`ANCHOR_SCAN_KINDS`] 单源——item 316 G2-b
    ///    扩 STEER）`meta.parts[]` 中 InlineData 的 `annotations.fileId` == 附件
    ///    id 的会话（agent executor 注锚——run 装配 user turn 与 steer 投递时写入，
    ///    用户输入不可伪造）。**不**以 text 列的 `[附件 file {id}: mime]` 标记行作
    ///    放行判据：标记行与用户正文共处 text 列，用户可自写同形文本伪造引用
    ///    （若据以放行即成「伪造 id 换读权」的越权面）；text 仅作候选行预筛（含
    ///    附件 UUID 的 USER 行），放行判据恒为 meta 锚精确命中（InlineData 形态 +
    ///    fileId 全等）。
    ///
    /// 已知边界（维持 403，安全方向不放大）：① 未来注册 TextExtractor 使附件走
    /// `Part::Text`（无 annotations 载体）时该附件无锚，协作者读仍属主/管理员；
    /// ② 文本超 transcript::INLINE_LIMIT（64KB）外置行 text 清空入 content_ref，
    /// 不在预筛命中内（锚仍在 meta 但预筛不命中——既有边界）。同附件被多会话
    /// 引用时返回全部归属会话（任一可读即放行——文件已被该会话上下文化）。
    async fn session_ids_of_row(
        &self,
        m: &db_entities::attachments::Model,
    ) -> AppResult<Vec<Uuid>> {
        if let Some(sid) = m.session_id {
            return Ok(vec![sid]);
        }
        let id_str = m.id.to_string();
        let rows = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::TenantId.eq(m.tenant_id))
            .filter(db_entities::session_events::Column::Kind.is_in(ANCHOR_SCAN_KINDS))
            .filter(db_entities::session_events::Column::Role.eq(transcript::EventRole::USER))
            .filter(db_entities::session_events::Column::Text.contains(&id_str))
            .all(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let mut out: Vec<Uuid> = Vec::new();
        for row in rows {
            if let Some(meta) = row.meta.as_ref()
                && meta_anchors_attachment(meta, &id_str)
                && !out.contains(&row.session_id)
            {
                out.push(row.session_id);
            }
        }
        Ok(out)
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
        let (bytes, mime, _) = self
            .read_in_session_with_filename(
                requester,
                is_platform_admin,
                attachment_id,
                session_owner_user_id,
                session_can_write,
            )
            .await?;
        Ok((bytes, mime))
    }

    /// [`Self::read_in_session`] 带展示名变体（item 282 B-3 附件落工作区工具）：
    /// 返回（字节，mime，文件名）——授权判定与 [`Self::read_in_session`] 完全同源
    /// （单一判定实现，本方法为其带名形态；`read_in_session` 丢名薄包装）。文件名
    /// 取对象 key 末段（store 时 `sanitize_filename` + `normalize_key` 形态：空白/
    /// 控制字符/路径分隔已清洗，整体小写），调用方若要用于宿主路径仍须自行消毒。
    pub async fn read_in_session_with_filename(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
        session_owner_user_id: Uuid,
        session_can_write: bool,
    ) -> AppResult<(Vec<u8>, String, String)> {
        let m = self
            .authorize_in_session(
                requester,
                is_platform_admin,
                attachment_id,
                session_owner_user_id,
                session_can_write,
            )
            .await?;
        self.read_bytes_with_filename(&m).await
    }

    /// [`Self::read_in_session_with_filename`] 的**有界**变体（item 282 B-3 评审
    /// O1）：授权判定完全同源（[`Self::authorize_in_session`]），读取前先按上限预检
    /// ——行记录 size 零 I/O 快拒 + 对象存储 HEAD 元信息二次预检（见
    /// [`Self::read_bytes_with_filename_bounded`]）：
    /// - 超限：返回 [`BoundedAttachment::TooLarge`]（**零整读、零落盘**——不把超限
    ///   对象整块拉入内存）；
    /// - 放行：返回 [`BoundedAttachment::Read`]，`bytes` 直接是对象存储 `Bytes`
    ///   （不经 `Vec` 复制），digest 校验与展示名口径同 [`Self::read_in_session_with_filename`]。
    ///
    /// 错误面同源：NotFound/Forbidden/存储错误与既有读路径一致（授权失败不泄露
    /// 附件存在性）。
    pub async fn read_in_session_with_filename_bounded(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
        session_owner_user_id: Uuid,
        session_can_write: bool,
        max_bytes: usize,
    ) -> AppResult<BoundedAttachment> {
        let m = self
            .authorize_in_session(
                requester,
                is_platform_admin,
                attachment_id,
                session_owner_user_id,
                session_can_write,
            )
            .await?;
        self.read_bytes_with_filename_bounded(&m, max_bytes).await
    }

    /// 会话代操作读授权门控（[`Self::read_in_session_with_filename`] 与有界变体
    /// 共用单源）：附件行存在 + D5 判定（属主 ∨ 平台管理员 ∨ 会话可写∧附件属主==
    /// 会话属主）。NotFound/Forbidden 语义不变。
    async fn authorize_in_session(
        &self,
        requester: Uuid,
        is_platform_admin: bool,
        attachment_id: Uuid,
        session_owner_user_id: Uuid,
        session_can_write: bool,
    ) -> AppResult<db_entities::attachments::Model> {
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
        Ok(m)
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
        self.store_with_origin(
            ORIGIN_WORKSPACE_ARTIFACT,
            None,
            tenant_id,
            owner_user_id,
            session_id,
            &filename,
            bytes,
        )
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
    /// 产物桥工具判定单源（server-core forwarder 摘取点同款消费——判定面一处
    /// 改、两处同步防漂移）。vision 编辑产物（G1）与 write/edit 工作区产物
    /// 同走产物卡通道。
    pub fn is_artifact_bridge_tool(tool: &str) -> bool {
        matches!(
            tool,
            "write_file" | "edit_file" | "vision_crop" | "vision_redact" | "vision_annotate"
        )
    }

    /// 工具响应产物桥（后端联动批 4，装配点共享单一逻辑）：write/edit_file 走
    /// 工作区抄送（判定成功响应带 path 字段 → [`ArtifactService::capture_workspace_file`]
    /// 抄送，产事件与行）；vision 编辑工具（G1 产物卡化）走响应直取分支——产物
    /// 已在 store_edited 入库（附件行与对象存储），桥只补信号面（SSE
    /// `ArtifactCreated` 与 transcript `artifact` 行），从响应 JSON 直取 fileId、
    /// filename、mime、size、digest 构造，跳过工作区读文件路径（无 path 语义）；
    /// filename 缺席防御性回落 `vision-artifact-{fileId}.png`。None = 非桥接
    /// 工具、失败响应、响应缺 fileId、工作区抄送失败（旁路 warn 由调用方记）。
    /// describe 纯文本回答无产物不涉及。
    pub async fn bridge_tool_response(
        &self,
        ctx: &ToolArtifactCtx,
        tool: &str,
        is_error: bool,
        response: &serde_json::Value,
    ) -> Option<(wire::SseEvent, transcript::NewSessionEvent)> {
        if is_error {
            return None;
        }
        if matches!(tool, "vision_crop" | "vision_redact" | "vision_annotate") {
            return vision_artifact_pair(tool, response);
        }
        if !matches!(tool, "write_file" | "edit_file") {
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
            origin: ORIGIN_WORKSPACE_ARTIFACT,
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
                "origin": ORIGIN_WORKSPACE_ARTIFACT,
            })),
            input_tokens: None,
            output_tokens: None,
        };
        Some((event, row))
    }
}

/// vision 编辑产物的信号面构造（G1）：工具响应直取 fileId/filename/mime/
/// size/digest →（SSE `ArtifactCreated` + transcript `artifact` 行）。响应缺
/// fileId → None（防御——描述性分支误入或旧响应形态）。事件与行同源同字段
///（wire 零新变体；object_key 恒空串——产物定位走 fileId，与工作区抄送同型）。
fn vision_artifact_pair(
    tool: &str,
    response: &serde_json::Value,
) -> Option<(wire::SseEvent, transcript::NewSessionEvent)> {
    let file_id = response
        .get("fileId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let mime = response
        .get("mime")
        .and_then(|v| v.as_str())
        .unwrap_or("image/png")
        .to_string();
    let size = u64::try_from(
        response
            .get("size")
            .and_then(|v| v.as_i64())
            .unwrap_or_default(),
    )
    .unwrap_or_default();
    let digest = response
        .get("digest")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let filename = response
        .get("filename")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("vision-artifact-{file_id}.png"));
    tracing::info!(file_id = %file_id, tool = %tool, "vision 编辑产物桥接（事件+行信号面）");
    let event = wire::SseEvent::ArtifactCreated {
        object_key: String::new(),
        digest: digest.clone(),
        filename: filename.clone(),
        mime: mime.clone(),
        size,
        file_id: file_id.clone(),
        origin: ORIGIN_VISION_ARTIFACT,
    };
    let row = transcript::NewSessionEvent {
        kind: transcript::EventKind::ARTIFACT,
        role: Some(transcript::EventRole::SYSTEM),
        agent_path: String::new(),
        text: Some(filename.clone()),
        content_ref: None,
        content_digest: None,
        meta: Some(serde_json::json!({
            "fileId": file_id,
            "digest": digest,
            "mime": mime,
            "size": size,
            "path": filename,
            "origin": ORIGIN_VISION_ARTIFACT,
        })),
        input_tokens: None,
        output_tokens: None,
    };
    Some((event, row))
}

/// 路径末段文件名（sanitize 前的展示名——路径分隔统一 '/' 处理；空回落 "file"）。
fn filename_of(rel: &str) -> &str {
    let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    if name.is_empty() { "file" } else { name }
}
