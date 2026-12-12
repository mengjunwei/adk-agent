// 统一分页器（cortex v2 第四节 AppPagination 对应物，React 版，无新依赖）。
// 三约定内置（页面无需各自处理）：
// ① 恒渲染——空数据也在表格底部靠右显示，不做条件隐藏（父组件不条件渲染本组件）；
// ② pageSizes 固定 [10, 20, 50, 100]；
// ③ pageSize 变更自动回第 1 页（onPageChange(1, newSize)）。
// layout 对齐 cortex：total + sizes + prev + pager + next + jumper。
import { useState } from 'react';

export const PAGE_SIZES = [10, 20, 50, 100] as const;

export interface PageChange {
  (page: number, pageSize: number): void;
}

export function AppPagination(props: {
  page: number;
  pageSize: number;
  total: number;
  onPageChange: PageChange;
}) {
  const { page, pageSize, total, onPageChange } = props;
  const [jumper, setJumper] = useState('');
  const totalPages = Math.max(1, Math.ceil(total / pageSize));

  const go = (p: number): void => {
    const clamped = Math.min(Math.max(1, p), totalPages);
    if (clamped !== page) onPageChange(clamped, pageSize);
  };

  const onSizeChange = (size: number): void => {
    // 约定③：pageSize 变更自动回第 1 页
    if (size !== pageSize) onPageChange(1, size);
  };

  const submitJumper = (): void => {
    const n = Number.parseInt(jumper, 10);
    if (!Number.isNaN(n)) go(n);
    setJumper('');
  };

  // 页码序列（当前页附近 5 格，首尾恒显，间隔省略号）
  const pages: (number | '…')[] = [];
  const start = Math.max(2, page - 2);
  const end = Math.min(totalPages - 1, page + 2);
  pages.push(1);
  if (start > 2) pages.push('…');
  for (let p = start; p <= end; p++) pages.push(p);
  if (end < totalPages - 1) pages.push('…');
  if (totalPages > 1) pages.push(totalPages);

  return (
    <div
      className="flex items-center justify-end gap-3 border-t border-[var(--border)] px-4 py-2.5 text-sm text-[var(--muted)]"
      data-testid="app-pagination"
    >
      <span>
        共 <span className="font-medium text-[var(--text)]">{total}</span> 条
      </span>
      <select
        aria-label="每页条数"
        className="rounded border border-[var(--border)] bg-[var(--tool-inset-bg)] px-1.5 py-0.5 text-xs text-[var(--text)]"
        value={pageSize}
        onChange={(e) => onSizeChange(Number(e.target.value))}
      >
        {PAGE_SIZES.map((s) => (
          <option key={s} value={s}>
            {s} 条/页
          </option>
        ))}
      </select>
      <span className="flex items-center gap-1">
        <button
          type="button"
          aria-label="上一页"
          className="rounded border border-[var(--border)] px-2 py-0.5 text-xs disabled:cursor-not-allowed disabled:opacity-40"
          disabled={page <= 1}
          onClick={() => go(page - 1)}
        >
          ‹
        </button>
        {pages.map((p, i) =>
          p === '…' ? (
            <span key={`gap-${i}`} className="px-1 text-xs">
              …
            </span>
          ) : (
            <button
              key={p}
              type="button"
              aria-label={`第 ${p} 页`}
              aria-current={p === page ? 'page' : undefined}
              className={`min-w-6 rounded border px-1.5 py-0.5 text-xs ${
                p === page
                  ? 'border-[var(--accent)] bg-[var(--accent-dim)] text-[var(--accent)]'
                  : 'border-[var(--border)] hover:border-[var(--accent)]'
              }`}
              onClick={() => go(p)}
            >
              {p}
            </button>
          ),
        )}
        <button
          type="button"
          aria-label="下一页"
          className="rounded border border-[var(--border)] px-2 py-0.5 text-xs disabled:cursor-not-allowed disabled:opacity-40"
          disabled={page >= totalPages}
          onClick={() => go(page + 1)}
        >
          ›
        </button>
      </span>
      <span className="flex items-center gap-1 text-xs">
        跳至
        <input
          aria-label="跳转页码"
          className="w-10 rounded border border-[var(--border)] bg-[var(--tool-inset-bg)] px-1 py-0.5 text-center text-xs text-[var(--text)]"
          value={jumper}
          onChange={(e) => setJumper(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') submitJumper();
          }}
          onBlur={submitJumper}
          placeholder={`${page}`}
        />
        页
      </span>
    </div>
  );
}

/**
 * 客户端分页钩子（六管理页先行；服务端分页随 R4 端点演进）。
 * 用法：const { paged, page, pageSize, onPageChange } = useClientPaging(items);
 * 表格渲染 paged，卡片底部恒渲染 <AppPagination ... />。
 */
export function useClientPaging<T>(items: T[]): {
  paged: T[];
  page: number;
  pageSize: number;
  onPageChange: PageChange;
} {
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState<number>(10);
  const total = items.length;
  const safePage = Math.min(page, Math.max(1, Math.ceil(total / pageSize)));
  const paged = items.slice((safePage - 1) * pageSize, safePage * pageSize);
  return {
    paged,
    page: safePage,
    pageSize,
    onPageChange: (p, s) => {
      setPage(p);
      setPageSize(s);
    },
  };
}
