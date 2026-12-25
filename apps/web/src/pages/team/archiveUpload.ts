// 压缩包上传前端共享校验（技能/插件上传对话框同源）：扩展名白名单 + 大小上限 +
// 明确错误文案（不走 window.alert，由对话框 Alert 展示）。后端仍按 magic bytes 与
// 解压预算做最终硬边界校验，前端校验仅作即时友好提示。

export const ARCHIVE_MAX_BYTES = 50 * 1024 * 1024; // 50 MiB，与后端默认 max_archive_bytes 一致
export const ARCHIVE_ACCEPT = '.zip,.tar.gz,.tgz,application/zip,application/gzip';

export function validateArchiveFile(file: Pick<File, 'name' | 'size'>): string | null {
  const lower = file.name.toLowerCase();
  if (lower.endsWith('.tar.xz') || lower.endsWith('.xz') || lower.endsWith('.txz')) {
    return '不支持 .tar.xz 压缩包，请选择 .zip 或 .tar.gz/.tgz 文件';
  }
  if (!lower.endsWith('.zip') && !lower.endsWith('.tar.gz') && !lower.endsWith('.tgz')) {
    return '仅支持 .zip、.tar.gz 或 .tgz 格式的压缩包';
  }
  if (file.size > ARCHIVE_MAX_BYTES) {
    return `压缩包大小超过 ${Math.round(ARCHIVE_MAX_BYTES / (1024 * 1024))}MB 上限，请精简后重试`;
  }
  if (file.size === 0) {
    return '压缩包文件为空，请重新选择';
  }
  return null;
}
