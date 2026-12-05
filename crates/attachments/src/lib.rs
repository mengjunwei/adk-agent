//! 附件处理：wire 附件到模型 Part 的转换与校验薄适配（设计 §1.2 内核层 attachments）。

mod doc;
mod input;

pub use input::{
    AttachmentInput, AttachmentNormalizer, NormalizeConfig, TextExtractor, to_content,
};
