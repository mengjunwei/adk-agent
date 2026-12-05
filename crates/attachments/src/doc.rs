//! 文本类文档抽取（txt/md/csv/json/xml 内置；pdf/docx 由 L3 扩展注入 `TextExtractor`）。

/// 内置支持的文本类 MIME（精确匹配；调用方已做小写归一）。
pub const TEXT_MIMES: [&str; 5] = [
    "text/plain",
    "text/markdown",
    "text/csv",
    "application/json",
    "application/xml",
];

/// UTF-8 文本抽取（内置文本类 MIME 的默认实现）。
pub fn extract_utf8(bytes: Vec<u8>) -> util::AppResult<String> {
    String::from_utf8(bytes).map_err(|_| util::AppError::Invalid("文本附件非 UTF-8".into()))
}
