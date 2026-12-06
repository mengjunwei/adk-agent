//! board 域错误（cortex BoardError 同款三态）。
use util::AppError;

#[derive(Debug)]
pub enum BoardError {
    /// 参数非法（频道名/负载超限/目标不存在等）
    Invalid(String),
    /// 权限拒绝（结构化 action/resource 供错误自省——codex 一手形态；当前唯一
    /// 构造点为预留，跨用户防线走静默跳过不构造）
    PermissionDenied {
        action: &'static str,
        resource: String,
    },
    /// 存储层失败（DB 错误原文封装）
    Storage(String),
}

impl From<BoardError> for AppError {
    fn from(e: BoardError) -> Self {
        match e {
            BoardError::Invalid(msg) => AppError::Invalid(msg),
            BoardError::PermissionDenied { action, resource } => {
                AppError::Invalid(format!("board permission denied: {action} on {resource}"))
            }
            BoardError::Storage(msg) => AppError::Database(msg),
        }
    }
}

impl From<sea_orm::DbErr> for BoardError {
    fn from(e: sea_orm::DbErr) -> Self {
        BoardError::Storage(e.to_string())
    }
}

pub type BoardResult<T> = Result<T, BoardError>;

impl std::fmt::Display for BoardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BoardError::Invalid(m) => write!(f, "Invalid board argument: {m}"),
            BoardError::PermissionDenied { action, resource } => {
                write!(f, "board permission denied: {action} on {resource}")
            }
            BoardError::Storage(m) => write!(f, "board storage failure: {m}"),
        }
    }
}

impl std::error::Error for BoardError {}
