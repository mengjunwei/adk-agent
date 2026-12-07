// 附件展示辅助（当轮实时链路）：大小格式化与图片形态判定。
// wire UploadAck.kind：1 图片 / 2 文档 / 3 文件（crates/wire/src/dto.rs 同源）。

/** 字节大小人性化展示（B/KB/MB，一位小数；<1KB 整数字节直出）。 */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** 图片形态判定：wire kind=1 或 mime image/* 双口径（任一命中即按缩略图渲染）。 */
export function isImageAttachment(a: { kind: number; mime: string }): boolean {
  return a.kind === 1 || a.mime.toLowerCase().startsWith('image/');
}
