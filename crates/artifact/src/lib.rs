//! 出站产物域：上传落对象存储（key 规范 uploads/{tenant}/{user}/…）、mime sniff、
//! 20MB 上限、归属校验代理读（§4.1 上传行、§6.1 mime sniff + 大小限制）。
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use util::{AppError, AppResult};
use uuid::Uuid;

pub const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

pub struct ArtifactService {
    storage: storage::ObjectStorage,
    db: db_core::Database,
}

impl ArtifactService {
    pub fn new(storage: storage::ObjectStorage, db: db_core::Database) -> Self {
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
    /// （空白折叠是 key 卫生的硬约束——storage::normalize_key 只做小写化与穿越拦截，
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
        // 落库 key 与物理存储同形：storage::normalize_key 会小写化/清洗，
        // GC scan_orphans 按物理 key 对照本列过滤孤儿，形态不一致会误删有引用对象
        let normalized_key = storage::normalize_key(&key)?;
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
    pub async fn read(
        &self,
        tenant_id: Uuid,
        requester: Uuid,
        is_admin: bool,
        attachment_id: Uuid,
    ) -> AppResult<(Vec<u8>, String)> {
        let m = db_entities::attachments::Entity::find_by_id(attachment_id)
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        if m.owner_user_id != requester && !is_admin {
            return Err(AppError::Forbidden);
        }
        let bytes = self.storage.get(&m.object_key).await?.to_vec(); // ObjectStorage::get 返回 Bytes
        if Sha256::digest(&bytes)[..] != m.digest[..] {
            return Err(AppError::ObjectStore("对象摘要不一致（9102 路径）".into()));
        }
        Ok((bytes, m.mime))
    }

    /// 删除：先删行后删对象（删行成功、对象删除失败残留孤儿对象，由 GC scan_orphans 兜底；
    /// 反序则残留悬挂行——读报 9102 而 GC 管不到行）。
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
        self.storage.delete(&m.object_key).await?;
        Ok(())
    }
}
