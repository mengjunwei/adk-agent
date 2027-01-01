// 附件展示辅助（当轮实时链路 + 回放下载链）：大小格式化、图片形态判定、
// Content-Disposition 下载名解析、字节下载直出。
// wire UploadAck.kind：1 图片 / 2 文档 / 3 文件（crates/wire/src/dto.rs 同源）。
import { fetchFile } from '@/utils/useAttachmentBlob';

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

/**
 * Content-Disposition 下载名解析（item 272 G2 回放下载链——Backend G5 同批补
 * 响应头，前端按契约先行）。RFC 6266/5987 口径：
 * 1. `filename*=`（RFC 5987 ext-value `charset'lang'percent-encoded`）优先——仅
 *    解 utf-8(ascii 同口径) 字符集，其余字符集不盲解（防 mojibake 下载名），
 *    percent 序列非法（decodeURIComponent 抛错）回退下一级；
 * 2. `filename="…"`（带引号，`\"`/`\\` 转义还原）；
 * 3. `filename=…`（裸 token）。
 * 皆缺或解出空白名返回 null（调用方兜 file-{id}）。ext-value 与裸参不互相误吞
 * （`filename*=` 的 `*` 不被 `filename\s*=` 匹配）。
 */
export function filenameFromDisposition(disposition: string | null | undefined): string | null {
  if (!disposition) return null;
  const ext = /filename\*\s*=\s*([\w-]+)'[^']*'([^;\s]+)/i.exec(disposition);
  if (ext && /^utf-?8$/i.test(ext[1] ?? '')) {
    try {
      const name = decodeURIComponent(ext[2] ?? '');
      if (name.trim()) return name.trim();
    } catch {
      // 非法 percent 序列：回退 filename 参
    }
  }
  const quoted = /filename\s*=\s*"((?:[^"\\]|\\.)*)"/i.exec(disposition);
  if (quoted) {
    const name = (quoted[1] ?? '').replace(/\\(.)/g, '$1').trim();
    if (name) return name;
  }
  const bare = /filename\s*=\s*([^;\s]+)/i.exec(disposition);
  const name = (bare?.[1] ?? '').replace(/"/g, '').trim();
  return name || null;
}

/**
 * 回放附件下载名（item 272 G2 回退链，任务书口径）：Content-Disposition 文件名
 * 优先（filename* → filename），缺席/解析为空回退 `file-{id}`。
 */
export function downloadNameOf(disposition: string | null | undefined, fileId: string): string {
  return filenameFromDisposition(disposition) ?? `file-${fileId}`;
}

/**
 * 附件字节下载（item 316 G7 F-3 自 MessageBubble ReplayFileAttachment 抽取）：
 * 经 `/api/files/{id}`（Bearer）拉字节 → Blob → `a[download]` 触发保存。库页卡片、
 * 会话抽屉、回放下载胶囊三处共用同一实现。下载名回退链：Content-Disposition
 * `filename*` → `filename` → `file-{id}`（downloadNameOf）。
 *
 * 失败抛出（!ok / 网络异常），调用方落失败态/可重试。点击同帧 revoke 会与下载
 * 起始抢跑（浏览器时序差异）——延迟释放 objectURL。不预取：只在用户点击时调用。
 */
export async function downloadAttachmentFile(fileId: string): Promise<void> {
  const res = await fetchFile(fileId);
  const blob = await res.blob();
  const name = downloadNameOf(res.headers.get('content-disposition'), fileId);
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
