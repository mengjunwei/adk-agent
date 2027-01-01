//! 框架标准件适配桥（item 150）：把自建出站产物域（[`crate::artifact::ArtifactService`]——
//! 对象存储 + attachments 行）适配为框架 `adk_artifact::ArtifactService` trait。
//! 纯库层——无 HTTP 路由暴露，既有出站域 API/行为零改动（本模块只做新增委托）。
//!
//! ## 键映射（框架三元组 → 我方存储身份）
//! - `app_name` → `attachments.tenant_id`（须为 UUID——非法即 InvalidInput）；
//! - `user_id` → `attachments.owner_user_id`（同上）；
//! - `session_id` → `attachments.session_id`（须为 UUID）；`user:` 前缀名 →
//!   `session_id = NULL`（用户级作用域——恰好复用出站域「会话归属解除」空档语义）；
//! - `file_name` → 框架名校验（空/路径分隔/`..` 拒绝；`user:` 判定在完整名上做，
//!   与 `InMemoryArtifactService` 同序）→ 取 `user:` 后裸名 →
//!   [`crate::artifact::ArtifactService::sanitize_filename`] → ASCII 小写（与
//!   `transcript::storage::normalize_key` 同形）→ 对象 key
//!   `uploads/{tenant}/{user}/{attachmentId}/{名}` 末段即逻辑名身份。因此
//!   `Report.TXT` 与 `report.txt` 在适配层是同一产物的两个版本（我方身份口径与
//!   物理 key 同形；框架按原名分身，此为已知映射收敛）。
//!
//! ## 版本语义
//! 每次保存 = 一条新 attachments 行 + 一个新对象（行即不可变版本）。版本号 = 同
//! (tenant, user, 作用域, 逻辑名) 行集按 (created_at, id) 升序的 1 基序号：
//! - 不带版本保存 → 追加下一版（实例内保存串行锁保证并发保存各得其一版——框架契约）；
//! - 带已存在版本保存 → `ErrorCategory::Conflict`（版本不可变）；
//! - 带空洞版本保存（> 行数+1）→ InvalidInput（序号语义无中间占位可物化——已知
//!   取舍，框架参考实现允许跳版而共享表无版本元数据列不可表示，见蓝图 §10）；
//! - versions() 返回降序（新→旧）——与 InMemory/File 两个参考实现的**行为**一致
//!   （trait 文档写 ascending、实现均降序，适配层从实现）；
//! - 删除中间版本后序号按剩余行压缩（同上取舍：删除按秩定位，删后重排）。
//!
//! ## 权限映射（框架 trait 无权限概念——适配层安全核心）
//! 全部读/列/删的行查询恒以 (tenant_id = app_name, owner_user_id = user_id) 双过滤，
//! 行集永不出寻址身份的作用域：跨用户/跨租户访问按 NotFound/空集收敛（与框架
//! not_found 口径一致，不泄漏存在性）；load 复用 [`crate::artifact::ArtifactService::read`]
//! 的属主校验 + sha256 digest 兜底；`user:` 作用域 = session NULL 行。写面身份
//! 存在性由 FK 兜底（owner_user_id FK→users、session_id FK→sessions——不存在的
//! 会话 id 落库即败）。实例内保存互斥使「并发保存各得其一版」契约在单实例内成立
//! （模块化单体 = 单进程单装配实例）。
//!
//! ## Part 载荷映射
//! `Text` → UTF-8 字节；`InlineData` → 内联字节；`FileData` 与其余控制面变体 →
//! InvalidInput（框架 GCS 后端同款口径：我方是内容存储，文件引用/控制面无内联
//! 字节可存）。载入重建为 `Part::InlineData { mime_type: 行 mime（我方 sniff
//! 口径）, data }`——字节内容往返保真，Part 变体不保留（框架 file 后端以 JSON
//! 整存 Part、GCS 后端存原始字节，我方取 GCS 形态）；20MB 上限适配层前置判定
//! → InvalidInput（`store` 自带的超限出口不会被触达）。
//!
//! ## 共表语义
//! 适配器与出站附件共用 attachments 表（schema 零改动）：HTTP 上传行会出现在
//! 适配层 list/list_user 视图中，反之适配层落的行对出站域读路径可见——同一用户
//! 产物库的两个入口，非隔离命名空间。
use crate::artifact::ArtifactService;
use adk_artifact::{
    DeleteRequest, ListRequest, ListResponse, LoadRequest, LoadResponse, SaveRequest, SaveResponse,
    USER_SCOPE_SESSION_ID, UserArtifact, VersionsRequest, VersionsResponse,
};
use adk_core::{AdkError, ErrorCategory, ErrorComponent, Part, Result as AdkResult};
use async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 基础设施/映射类错误的统一码（框架错误码命名空间 artifact.*；分类差异在
/// category——NotFound/Forbidden 之外的内部故障不细分码，细节不透出）。
const ERR_ADAPTER_INTERNAL: &str = "artifact.adapter_internal";

/// 适配器：委托同一 [`ArtifactService`] 实例（同库同存储），行查询自持 db 句柄。
pub struct AdkArtifactAdapter {
    inner: std::sync::Arc<ArtifactService>,
    db: db_core::Database,
    /// 保存串行锁：版本号（行数+1）判定与落库须原子——并发保存各得其一版。
    save_lock: tokio::sync::Mutex<()>,
}

impl AdkArtifactAdapter {
    pub fn new(inner: std::sync::Arc<ArtifactService>, db: db_core::Database) -> Self {
        Self {
            inner,
            db,
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// 按寻址身份取行（作用域精确匹配：用户级 = session NULL，会话级 = Some），
    /// (created_at, id) 升序——版本序号即此序。
    async fn scoped_rows(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        user_scope: bool,
        session_id: Uuid,
    ) -> AppResult<Vec<db_entities::attachments::Model>> {
        let base = db_entities::attachments::Entity::find()
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .filter(db_entities::attachments::Column::OwnerUserId.eq(user_id));
        let scoped = if user_scope {
            base.filter(db_entities::attachments::Column::SessionId.is_null())
        } else {
            base.filter(db_entities::attachments::Column::SessionId.eq(Some(session_id)))
        };
        scoped
            .order_by_asc(db_entities::attachments::Column::CreatedAt)
            .order_by_asc(db_entities::attachments::Column::Id)
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }

    /// list 语义行集：会话行 ∪ 用户级行（框架 list 合并 `user:` 作用域）。
    async fn session_plus_user_rows(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        session_id: Uuid,
    ) -> AppResult<Vec<db_entities::attachments::Model>> {
        db_entities::attachments::Entity::find()
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .filter(db_entities::attachments::Column::OwnerUserId.eq(user_id))
            .filter(
                Condition::any()
                    .add(db_entities::attachments::Column::SessionId.eq(Some(session_id)))
                    .add(db_entities::attachments::Column::SessionId.is_null()),
            )
            .order_by_asc(db_entities::attachments::Column::CreatedAt)
            .order_by_asc(db_entities::attachments::Column::Id)
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }

    /// 逻辑名匹配的行集（保持 (created_at, id) 升序）。名字在内存过滤——key 末段
    /// 等值比较（SQL LIKE 的 `_` 通配歧义规避），量级 = 单用户附件行数。
    async fn named_rows(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        user_scope: bool,
        session_id: Uuid,
        name_key: &str,
    ) -> AppResult<Vec<db_entities::attachments::Model>> {
        Ok(self
            .scoped_rows(tenant_id, user_id, user_scope, session_id)
            .await?
            .into_iter()
            .filter(|m| key_name_of(&m.object_key) == name_key)
            .collect())
    }

    /// 全量行集（主体导出/擦除面 list_user/delete_user 用）。
    async fn user_rows(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> AppResult<Vec<db_entities::attachments::Model>> {
        db_entities::attachments::Entity::find()
            .filter(db_entities::attachments::Column::TenantId.eq(tenant_id))
            .filter(db_entities::attachments::Column::OwnerUserId.eq(user_id))
            .order_by_asc(db_entities::attachments::Column::CreatedAt)
            .order_by_asc(db_entities::attachments::Column::Id)
            .all(self.db.conn())
            .await
            .map_err(db_err)
    }
}

/// 寻址身份：框架三元组 + 文件名解析产物。
struct Address {
    tenant_id: Uuid,
    user_id: Uuid,
    session_id: Uuid,
    /// `user:` 前缀 → 用户级作用域（session NULL 行）。
    user_scope: bool,
    /// 存储裸名（sanitize 输入——对象 key 末段由此生成）。
    bare_name: String,
    /// 逻辑名身份：sanitize + ASCII 小写（与 transcript::storage::normalize_key 同形）。
    name_key: String,
}

/// 框架寻址解析（全部操作前置——校验序与 InMemoryArtifactService 一致：
/// 文件名 → 保留会话段 → 三元组 UUID 形）。
fn resolve_address(
    app_name: &str,
    user_id: &str,
    session_id: &str,
    file_name: &str,
) -> AdkResult<Address> {
    validate_file_name(file_name)?;
    check_reserved_session(session_id)?;
    let tenant_id = parse_uuid("app name", app_name)?;
    let user_id = parse_uuid("user id", user_id)?;
    let session_uuid = parse_uuid("session id", session_id)?;
    let (user_scope, bare) = match file_name.strip_prefix("user:") {
        Some(rest) => (true, rest),
        None => (false, file_name),
    };
    let sanitized = ArtifactService::sanitize_filename(bare);
    let name_key = sanitized.to_ascii_lowercase();
    Ok(Address {
        tenant_id,
        user_id,
        session_id: session_uuid,
        user_scope,
        bare_name: sanitized,
        name_key,
    })
}

/// 对象 key 末段 = 逻辑名（store 落库 key 与物理存储同形：小写化后的 sanitize 名）。
fn key_name_of(object_key: &str) -> &str {
    object_key.rsplit('/').next().unwrap_or("")
}

fn parse_uuid(field: &str, value: &str) -> AdkResult<Uuid> {
    Uuid::parse_str(value).map_err(|_| invalid_identifier(field, value))
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// AppError → 框架 AdkError 映射（细节不透出纪律与 ErrorEnvelope 同口径：
/// Database/ObjectStore/Internal 等基础设施细节收敛 Internal；调用方数据错误保留消息）。
fn map_err(e: AppError) -> AdkError {
    // 基础设施细节不透出，但根因留日志（MediaStore/编辑产物链路排障锚）
    if matches!(
        e,
        AppError::Database(_) | AppError::ObjectStore(_) | AppError::Internal(_)
    ) {
        tracing::debug!(error = %e, "adk_adapter 存储操作失败（细节收敛 Internal）");
    }
    let (category, message) = match &e {
        AppError::NotFound => (ErrorCategory::NotFound, "artifact not found".to_string()),
        AppError::Forbidden => (
            ErrorCategory::Forbidden,
            "artifact access denied".to_string(),
        ),
        AppError::Invalid(m) | AppError::Validation(m) => (ErrorCategory::InvalidInput, m.clone()),
        AppError::Conflict(m) => (ErrorCategory::Conflict, m.clone()),
        _ => (
            ErrorCategory::Internal,
            "artifact storage operation failed".to_string(),
        ),
    };
    if category == ErrorCategory::NotFound {
        return AdkError::not_found(ErrorComponent::Artifact, "artifact.not_found", message);
    }
    AdkError::new(
        ErrorComponent::Artifact,
        category,
        ERR_ADAPTER_INTERNAL,
        message,
    )
}

/// 框架 not_found 形（is_not_found() 对全部后端成立）。
fn artifact_not_found(file_name: &str, version: Option<i64>) -> AdkError {
    let message = match version {
        Some(version) => format!(
            "artifact '{file_name}' has no version {version}; list its versions to see which exist"
        ),
        None => format!("artifact '{file_name}' was not found; save it before loading it"),
    };
    AdkError::not_found(ErrorComponent::Artifact, "artifact.not_found", message)
}

fn invalid_file_name(file_name: &str, rule: &str) -> AdkError {
    AdkError::new(
        ErrorComponent::Artifact,
        ErrorCategory::InvalidInput,
        "artifact.invalid_name",
        format!("invalid artifact file name '{file_name}': {rule}"),
    )
}

fn invalid_identifier(field: &str, value: &str) -> AdkError {
    AdkError::new(
        ErrorComponent::Artifact,
        ErrorCategory::InvalidInput,
        "artifact.invalid_identifier",
        format!(
            "invalid artifact {field} '{value}': the adapter requires platform UUID identifiers"
        ),
    )
}

/// 保留会话段（与框架 service.rs 同文案同码——user: 作用域以文件名前缀表达，
/// 会话参数不得占用该名）。
fn check_reserved_session(session_id: &str) -> AdkResult<()> {
    if session_id == USER_SCOPE_SESSION_ID {
        return Err(AdkError::new(
            ErrorComponent::Artifact,
            ErrorCategory::InvalidInput,
            "artifact.reserved_session_id",
            format!(
                "invalid artifact session id '{USER_SCOPE_SESSION_ID}': it names the scope that \
                 `user:` artifacts share across sessions; use another session id"
            ),
        ));
    }
    Ok(())
}

/// 框架文件名校验（与 InMemoryArtifactService/FileArtifactService 同规则同码）。
fn validate_file_name(file_name: &str) -> AdkResult<()> {
    if file_name.is_empty() {
        return Err(invalid_file_name(file_name, "the name is empty"));
    }
    if file_name.contains('/')
        || file_name.contains('\\')
        || file_name == "."
        || file_name == ".."
        || file_name.contains("..")
    {
        return Err(invalid_file_name(
            file_name,
            "path separators and traversal patterns are not allowed",
        ));
    }
    Ok(())
}

/// 版本已存在（与框架 service.rs 同码——ErrorCategory::Conflict）。
fn version_exists(file_name: &str, version: i64) -> AdkError {
    AdkError::new(
        ErrorComponent::Artifact,
        ErrorCategory::Conflict,
        "artifact.version_exists",
        format!(
            "artifact '{file_name}' already has version {version}; versions are never \
             replaced, so save without a version to append a new one"
        ),
    )
}

/// Part → 我方存储字节（内容库只收内联内容；控制面/引用变体拒绝）。
fn part_bytes(file_name: &str, part: &Part) -> AdkResult<Vec<u8>> {
    match part {
        Part::Text { text } => Ok(text.clone().into_bytes()),
        Part::InlineData { data, .. } => Ok(data.clone()),
        Part::FileData { .. }
        | Part::Thinking { .. }
        | Part::FunctionCall { .. }
        | Part::FunctionResponse { .. }
        | Part::ServerToolCall { .. }
        | Part::ServerToolResponse { .. }
        | Part::EmbeddedResource { .. } => Err(AdkError::new(
            ErrorComponent::Artifact,
            ErrorCategory::InvalidInput,
            "artifact.unsupported_part",
            format!(
                "artifact '{file_name}': only text and inline-data parts carry storable \
                 bytes; file references and control-plane parts have none"
            ),
        )),
    }
}

/// 版本参数 → 行下标（1 基序号；非正/越界 → None）。
fn version_index(version: i64, len: usize) -> Option<usize> {
    usize::try_from(version)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .filter(|i| *i < len)
}

#[async_trait]
impl adk_artifact::ArtifactService for AdkArtifactAdapter {
    async fn save(&self, req: SaveRequest) -> AdkResult<SaveResponse> {
        let addr = resolve_address(&req.app_name, &req.user_id, &req.session_id, &req.file_name)?;
        let bytes = part_bytes(&req.file_name, &req.part)?;
        // 20MB 上限适配层前置判定（框架 ErrorCategory 映射——InvalidInput）；
        // store 自带的超限出口不会被触达，避免 ObjectStore 变体歧义。
        if bytes.len() > crate::artifact::MAX_UPLOAD_BYTES {
            return Err(AdkError::new(
                ErrorComponent::Artifact,
                ErrorCategory::InvalidInput,
                "artifact.payload_too_large",
                format!(
                    "artifact '{}' exceeds the {} MiB payload limit",
                    req.file_name,
                    crate::artifact::MAX_UPLOAD_BYTES / (1024 * 1024)
                ),
            ));
        }
        // 版本判定与落库原子（实例内互斥——并发保存各得其一版）。
        let _guard = self.save_lock.lock().await;
        let rows = self
            .named_rows(
                addr.tenant_id,
                addr.user_id,
                addr.user_scope,
                addr.session_id,
                &addr.name_key,
            )
            .await
            .map_err(map_err)?;
        let version = match req.version {
            None => rows.len() as i64 + 1,
            Some(v) => {
                if version_index(v, rows.len()).is_some() {
                    return Err(version_exists(&req.file_name, v));
                }
                let next = rows.len() as i64 + 1;
                if v != next {
                    return Err(AdkError::new(
                        ErrorComponent::Artifact,
                        ErrorCategory::InvalidInput,
                        "artifact.version_gap",
                        format!(
                            "artifact '{file}' cannot materialize version {v}: adapter storage \
                             numbers versions by row rank, so only version {next} (the next \
                             rank) is appendable",
                            file = req.file_name
                        ),
                    ));
                }
                v
            }
        };
        // 用户级作用域 → session NULL（归属解除语义）；会话级 → FK 兜底存在性。
        let session = if addr.user_scope {
            None
        } else {
            Some(addr.session_id)
        };
        self.inner
            .store_with_origin(
                crate::artifact::ORIGIN_FRAMEWORK_ARTIFACT,
                None,
                addr.tenant_id,
                addr.user_id,
                session,
                &addr.bare_name,
                bytes,
            )
            .await
            .map_err(map_err)?;
        Ok(SaveResponse { version })
    }

    async fn load(&self, req: LoadRequest) -> AdkResult<LoadResponse> {
        let addr = resolve_address(&req.app_name, &req.user_id, &req.session_id, &req.file_name)?;
        let rows = self
            .named_rows(
                addr.tenant_id,
                addr.user_id,
                addr.user_scope,
                addr.session_id,
                &addr.name_key,
            )
            .await
            .map_err(map_err)?;
        let model = match req.version {
            Some(v) => match version_index(v, rows.len()).map(|i| &rows[i]) {
                Some(m) => m,
                None => return Err(artifact_not_found(&req.file_name, Some(v))),
            },
            None => match rows.last() {
                Some(m) => m,
                None => return Err(artifact_not_found(&req.file_name, None)),
            },
        };
        // 复用出站域代理读（属主校验 + sha256 digest 兜底）——行集已按寻址身份
        // 过滤，属主校验恒过（防御纵深二次断言）。
        let (bytes, mime) = self
            .inner
            .read(addr.user_id, false, model.id)
            .await
            .map_err(map_err)?;
        Ok(LoadResponse {
            part: Part::InlineData {
                mime_type: mime,
                data: bytes,
                uri: None,
                annotations: None,
            },
        })
    }

    async fn delete(&self, req: DeleteRequest) -> AdkResult<()> {
        let addr = resolve_address(&req.app_name, &req.user_id, &req.session_id, &req.file_name)?;
        let rows = self
            .named_rows(
                addr.tenant_id,
                addr.user_id,
                addr.user_scope,
                addr.session_id,
                &addr.name_key,
            )
            .await
            .map_err(map_err)?;
        let targets: Vec<Uuid> = match req.version {
            // 删不存在的版本幂等 Ok（与两个参考实现一致）。
            Some(v) => match version_index(v, rows.len()).map(|i| rows[i].id) {
                Some(id) => vec![id],
                None => return Ok(()),
            },
            None => rows.iter().map(|m| m.id).collect(),
        };
        // 行先删对象后删（出站域删序——GC 兜底残留对象）。
        for id in targets {
            self.inner
                .delete(addr.tenant_id, id)
                .await
                .map_err(map_err)?;
        }
        Ok(())
    }

    async fn list(&self, req: ListRequest) -> AdkResult<ListResponse> {
        check_reserved_session(&req.session_id)?;
        let tenant_id = parse_uuid("app name", &req.app_name)?;
        let user_id = parse_uuid("user id", &req.user_id)?;
        let session_id = parse_uuid("session id", &req.session_id)?;
        let rows = self
            .session_plus_user_rows(tenant_id, user_id, session_id)
            .await
            .map_err(map_err)?;
        let mut names: Vec<String> = rows
            .iter()
            .map(|m| {
                let name = key_name_of(&m.object_key);
                // 用户级行（session NULL）按框架口径带 `user:` 前缀回显。
                if m.session_id.is_none() {
                    format!("user:{name}")
                } else {
                    name.to_string()
                }
            })
            .collect();
        names.sort();
        names.dedup();
        Ok(ListResponse { file_names: names })
    }

    async fn versions(&self, req: VersionsRequest) -> AdkResult<VersionsResponse> {
        let addr = resolve_address(&req.app_name, &req.user_id, &req.session_id, &req.file_name)?;
        let rows = self
            .named_rows(
                addr.tenant_id,
                addr.user_id,
                addr.user_scope,
                addr.session_id,
                &addr.name_key,
            )
            .await
            .map_err(map_err)?;
        if rows.is_empty() {
            return Err(artifact_not_found(&req.file_name, None));
        }
        let mut versions: Vec<i64> = (1..=rows.len() as i64).collect();
        versions.reverse(); // 降序（新→旧）——与两个参考实现行为一致
        Ok(VersionsResponse { versions })
    }

    async fn list_user(&self, app_name: &str, user_id: &str) -> AdkResult<Vec<UserArtifact>> {
        let tenant_id = parse_uuid("app name", app_name)?;
        let user_id = parse_uuid("user id", user_id)?;
        let rows = self.user_rows(tenant_id, user_id).await.map_err(map_err)?;
        // 版本号 = (作用域, 逻辑名) 分组内的行序（1 基）；组间按框架口径
        // (session, name, version) 排序（None=用户级 < Some，Rust Option 序）。
        let mut groups: std::collections::BTreeMap<
            (bool, String),
            Vec<db_entities::attachments::Model>,
        > = std::collections::BTreeMap::new();
        for m in rows {
            let name = key_name_of(&m.object_key).to_string();
            groups
                .entry((m.session_id.is_none(), name))
                .or_default()
                .push(m);
        }
        let mut artifacts: Vec<UserArtifact> = Vec::new();
        for ((user_scope, name), group) in groups {
            for (idx, m) in group.iter().enumerate() {
                artifacts.push(UserArtifact {
                    session_id: if user_scope {
                        None
                    } else {
                        m.session_id.map(|s| s.to_string())
                    },
                    file_name: if user_scope {
                        format!("user:{name}")
                    } else {
                        name.clone()
                    },
                    version: (idx + 1) as i64,
                    mime_type: Some(m.mime.clone()),
                    size: u64::try_from(m.size).unwrap_or_default(),
                });
            }
        }
        artifacts.sort_by(|a, b| {
            (&a.session_id, &a.file_name, a.version).cmp(&(&b.session_id, &b.file_name, b.version))
        });
        Ok(artifacts)
    }

    async fn delete_user(&self, app_name: &str, user_id: &str) -> AdkResult<u64> {
        let tenant_id = parse_uuid("app name", app_name)?;
        let user_id = parse_uuid("user id", user_id)?;
        let rows = self.user_rows(tenant_id, user_id).await.map_err(map_err)?;
        let deleted = rows.len() as u64;
        // 共表语义：主体擦除覆盖该用户全部产物行（含出站附件入口落的行——
        // 同一产物库的两个入口，擦除按行集全集；见模块文档与蓝图 §10）。
        for m in rows {
            self.inner.delete(tenant_id, m.id).await.map_err(map_err)?;
        }
        Ok(deleted)
    }

    async fn health_check(&self) -> AdkResult<()> {
        // 存储探针：业务库可达性（对象存储连通性在每次真实读写自证——AppError
        // 映射 Internal）。错误经 with_source 保留原始 DbErr 供日志，消息不透出细节。
        db_entities::attachments::Entity::find()
            .limit(1)
            .all(self.db.conn())
            .await
            .map(|_| ())
            .map_err(|e| {
                AdkError::internal(
                    ErrorComponent::Artifact,
                    ERR_ADAPTER_INTERNAL,
                    "artifact adapter storage probe failed",
                )
                .with_source(e)
            })
    }
}
