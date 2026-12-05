//! board 域错误（cortex BoardError 同款三态）。
use util::AppError;

#[derive(Debug)]
pub enum BoardError {
    /// 参数非法（频道名/负载超限/目标不存在等）
    Invalid(String),
    /// 预留（cortex 同款：grep 全库无构造点，跨用户防线走静默跳过）
    PermissionDenied,
    /// 存储层失败（DB 错误原文封装）
    Storage(String),
}

impl From<BoardError> for AppError {
    fn from(e: BoardError) -> Self {
        match e {
            BoardError::Invalid(msg) => AppError::Invalid(msg),
            BoardError::PermissionDenied => {
                AppError::Invalid("board 操作权限不足".into())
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
            BoardError::Invalid(m) => write!(f, "board 参数非法：{m}"),
            BoardError::PermissionDenied => write!(f, "board 操作权限不足"),
            BoardError::Storage(m) => write!(f, "board 存储失败：{m}"),
        }
    }
}

impl std::error::Error for BoardError {}
