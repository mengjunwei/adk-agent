//! adk-skill `SkillError` → 平台 `AppError` 映射（错误一律经 `util::AppError`/
//! `AppResult` 出口纪律的唯一收敛点）。
//!
//! 裁定：校验类（Yaml/InvalidFrontmatter/MissingField/Validation——用户输入问题）
//! → `AppError::Invalid`（管理 API 422 面）；环境/运行时类（Io/InvalidSkillsRoot/
//! IndexError——部署与磁盘问题）→ `AppError::Internal`。
//!
//! 实现为自由映射函数而非 `From<SkillError> for AppError`：两类型均属外部 crate，
//! impl 违反孤儿规则。`vertex-skill-registry` 系列变体不编译进依赖树（平台不开该
//! feature）；match 按当前变体面穷尽且不放 wildcard——未来 feature 面变化由编译器
//! 暴露补齐，防静默吞错。
use util::AppError;

pub(super) fn into_app_error(err: adk_skill::SkillError) -> AppError {
    use adk_skill::SkillError;
    match err {
        SkillError::Yaml { message } => {
            AppError::Invalid(format!("skill frontmatter YAML 无效：{message}"))
        }
        SkillError::InvalidFrontmatter { message, .. } => {
            AppError::Invalid(format!("skill frontmatter 无效：{message}"))
        }
        SkillError::MissingField { field, .. } => {
            AppError::Invalid(format!("skill frontmatter 缺必填字段 `{field}`"))
        }
        SkillError::Validation(message) => {
            AppError::Invalid(format!("skill 名校验失败：{message}"))
        }
        SkillError::Io(e) => AppError::Internal(format!("skill 文件 IO 失败：{e}")),
        SkillError::InvalidSkillsRoot(path) => {
            AppError::Internal(format!("skills 根目录无效：{}", path.display()))
        }
        SkillError::IndexError(message) => AppError::Internal(format!("skill 索引错误：{message}")),
    }
}

/// 物化落盘 IO 错误 → Internal（SkillError::Io 不覆盖直接 tokio::fs 调用）。
pub(super) fn io_err(e: std::io::Error) -> AppError {
    AppError::Internal(format!("物化文件 IO 失败：{e}"))
}
