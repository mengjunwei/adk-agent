//! 路由模块：端点组 A（Task 11：auth/sessions/run/uploads）+ 端点组 B
//! （Task 12：providers/models、mcp 管理、规则、审计检索、管理面、静态托管）。
pub mod audit_logs;
pub mod auth;
pub mod goals;
pub mod health;
pub mod mcp_servers;
pub mod platform;
pub mod plugins;
pub mod projects;
pub mod providers;
pub mod rules;
pub mod run;
pub mod schedules;
pub mod sessions;
pub mod sharing;
#[cfg(feature = "skill")]
pub mod skills;
pub mod static_files;
pub mod subagents;
pub mod team;
pub mod tenant;
pub mod uploads;

pub use run::RunRegistry;

/// DbErr → AppError 统一映射（auth.rs/sessions.rs 同款惯例；db-core 不提供 map_db_err）。
pub(crate) fn db_err(e: sea_orm::DbErr) -> util::AppError {
    util::AppError::Database(e.to_string())
}

/// 技能/插件压缩包 multipart 公共解析结果（file 二进制 + replace 开关 + 可选显示名）。
pub(crate) struct ArchiveMultipartFields {
    pub bytes: Vec<u8>,
    pub filename: Option<String>,
    pub replace: bool,
    pub display_name: Option<String>,
}

/// 读取上传压缩包 multipart（不手设 Content-Type；replace 支持 multipart 文本字段
/// `"true"`/`"1"`，与 query `?replace=true` 由调用方或合并生效）。单字段先取元信息再取 bytes。
pub(crate) async fn read_archive_multipart(
    mp: &mut axum::extract::Multipart,
    hard_max_bytes: usize,
) -> Result<ArchiveMultipartFields, util::AppError> {
    let mut bytes: Option<Vec<u8>> = None;
    let mut filename: Option<String> = None;
    let mut replace = false;
    let mut display_name: Option<String> = None;
    loop {
        let field = mp.next_field().await.map_err(|e| {
            if e.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
                util::AppError::Org(
                    util::ErrorCode::ARCHIVE_TOO_LARGE,
                    format!("上传压缩包超过大小上限（请求体超路由限制）：{e}"),
                )
            } else {
                util::AppError::Invalid(format!("multipart 解析失败：{e}"))
            }
        })?;
        let Some(field) = field else {
            break;
        };
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "file" => {
                filename = field.file_name().map(str::to_string);
                let data = field.bytes().await.map_err(|e| {
                    if e.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
                        util::AppError::Org(
                            util::ErrorCode::ARCHIVE_TOO_LARGE,
                            format!("上传压缩包超过大小上限：{e}"),
                        )
                    } else {
                        util::AppError::Invalid(format!("读取上传文件失败：{e}"))
                    }
                })?;
                if data.len() > hard_max_bytes {
                    return Err(util::AppError::Org(
                        util::ErrorCode::ARCHIVE_TOO_LARGE,
                        format!("压缩包超过大小上限 {} MiB", hard_max_bytes / (1024 * 1024)),
                    ));
                }
                bytes = Some(data.to_vec());
            }
            "replace" => {
                let t = field
                    .text()
                    .await
                    .map_err(|e| util::AppError::Invalid(format!("读取 replace 字段失败：{e}")))?;
                let tl = t.trim().to_ascii_lowercase();
                replace = tl == "true" || tl == "1";
            }
            "displayName" | "display_name" => {
                let t = field.text().await.map_err(|e| {
                    util::AppError::Invalid(format!("读取 displayName 字段失败：{e}"))
                })?;
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    display_name = Some(trimmed.to_string());
                }
            }
            _ => {}
        }
    }
    let bytes =
        bytes.ok_or_else(|| util::AppError::Invalid("multipart 缺少 file 文件字段".into()))?;
    if bytes.is_empty() {
        return Err(util::AppError::Invalid("上传压缩包为空文件".into()));
    }
    Ok(ArchiveMultipartFields {
        bytes,
        filename,
        replace,
        display_name,
    })
}
