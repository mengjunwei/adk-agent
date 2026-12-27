//! 附件处理：wire 附件到模型 Part 的转换与校验薄适配（设计 §1.2 内核层 attachments）。

/// artifact 模块（原 artifact crate，item 160 期 6 并入）：出站产物——上传落对象
/// 存储/mime sniff/20MB 上限/归属校验代理读 + adk-artifact 适配桥（feature "artifact"
/// 门控——L3 管理面随消费方显式开启，L2 附件归一化默认面不变）。
#[cfg(feature = "artifact")]
pub mod artifact;

mod doc;
mod input;

pub use input::{
    AttachmentInput, AttachmentNormalizer, NormalizeConfig, TextExtractor, to_content,
};
