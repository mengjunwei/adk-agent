// Commit 2 预写：时间列格式化工具（六页通用，cell-muted mono 语言）。
// 放行后落位 apps/web/src/utils/format.ts（新文件）。
/** RFC3339 → 本地短格式；空值/非法值回落占位符。 */
export function formatTime(v: string | null | undefined, placeholder = '—'): string {
  if (!v) return placeholder;
  const d = new Date(v);
  return Number.isNaN(d.getTime()) ? v : d.toLocaleString('zh-CN', { hour12: false });
}
