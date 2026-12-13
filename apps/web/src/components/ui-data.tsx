// 数据展示组件组（FE1b 草稿）：Toolbar/SearchInput/DataTable/Tag/IconBtn/
// Pagination/EmptyState/TableSkeleton——cortex 参照模式的 React 实现。
// 纯 Tailwind 4 任意值 + index.css 既有类与 token，无组件库、无新依赖。
import type { ReactNode } from 'react';
import { useState } from 'react';
import { Icon, type IconName } from './feIcons';

// ---- Toolbar（.page-toolbar 既有类：卡片化顶栏）----

export function Toolbar(props: { left?: ReactNode; right?: ReactNode }) {
  return (
    <div className="page-toolbar">
      <div className="page-toolbar-left">{props.left}</div>
      <div className="page-toolbar-right">{props.right}</div>
    </div>
  );
}

export function SearchInput(props: {
  value: string;
  onChange(v: string): void;
  placeholder: string;
}) {
  return (
    <div className="relative">
      <Icon
        name="search"
        size={14}
        className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--muted)]"
      />
      <input
        className="form-control w-56 pl-8 pr-7"
        value={props.value}
        placeholder={props.placeholder}
        onChange={(e) => props.onChange(e.target.value)}
      />
      {props.value ? (
        <button
          type="button"
          aria-label="清空搜索"
          className="absolute right-2 top-1/2 -translate-y-1/2 cursor-pointer text-[var(--muted)] hover:text-[var(--text-h)]"
          onClick={() => props.onChange('')}
        >
          <Icon name="x" size={13} />
        </button>
      ) : null}
    </div>
  );
}

// ---- Tag（plain 语言：dim 底 + 同系边 + 前景色）----

export type TagTone = 'success' | 'danger' | 'neutral' | 'accent';

const TAG_TONE: Record<TagTone, string> = {
  success: 'border-[rgba(52,211,153,0.35)] bg-[rgba(52,211,153,0.1)] text-[var(--done)]',
  danger: 'border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] text-[var(--error)]',
  neutral: 'border-[var(--border)] bg-[rgba(148,163,184,0.08)] text-[var(--muted)]',
  accent: 'border-[rgba(56,189,248,0.3)] bg-[var(--accent-dim)] text-[var(--accent)]',
};

export function Tag(props: { tone?: TagTone; children: ReactNode }) {
  return (
    <span
      className={`inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs leading-5 ${TAG_TONE[props.tone ?? 'neutral']}`}
    >
      {props.children}
    </span>
  );
}

// ---- IconBtn（操作列 link 图标按钮 + 原生 title tooltip）----

export function IconBtn(props: {
  icon: IconName;
  label: string;
  tone?: 'default' | 'danger' | 'success';
  disabled?: boolean;
  onClick(): void;
}) {
  const color =
    props.tone === 'danger'
      ? 'text-[var(--error)] hover:bg-[rgba(248,113,113,0.1)]'
      : props.tone === 'success'
        ? 'text-[var(--done)] hover:bg-[rgba(52,211,153,0.1)]'
        : 'text-[var(--muted)] hover:bg-[rgba(56,189,248,0.1)] hover:text-[var(--accent)]';
  return (
    <button
      type="button"
      title={props.label}
      aria-label={props.label}
      disabled={props.disabled}
      className={`cursor-pointer rounded-[var(--radius-sm)] p-1.5 transition-colors disabled:cursor-not-allowed disabled:opacity-40 ${color}`}
      onClick={props.onClick}
    >
      <Icon name={props.icon} size={15} />
    </button>
  );
}

// ---- DataTable（泛型：斑马纹 + sticky 表头 + 溢出 title + 空/加载 slot）----

export interface Column<T> {
  key: string;
  header: ReactNode;
  /** 列类（宽度/对齐），如 "w-40" / "text-center" */
  className?: string;
  /** 溢出悬浮全显（原生 title；返回 undefined 不加） */
  titleOf?(row: T): string | undefined;
  render(row: T): ReactNode;
}

export function DataTable<T>(props: {
  columns: Column<T>[];
  rows: T[] | null;
  rowKey(row: T): string;
  empty?: ReactNode;
  testId?: string;
}) {
  const { columns, rows, rowKey } = props;
  return (
    <div className="data-list-wrapper flex-1 overflow-auto" data-testid={props.testId ?? 'data-table'}>
      {rows === null ? (
        <TableSkeleton />
      ) : rows.length === 0 && props.empty ? (
        props.empty
      ) : (
        <table className="w-full text-sm">
          <thead className="sticky top-0 z-10">
            <tr className="border-b border-[var(--border)] bg-[var(--card)] text-left text-[var(--muted)]">
              {columns.map((c) => (
                <th key={c.key} className={`px-4 py-2.5 font-medium ${c.className ?? ''}`}>
                  {c.header}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, i) => (
              <tr
                key={rowKey(row)}
                className={`border-b border-[var(--border)] last:border-b-0 hover:bg-[rgba(56,189,248,0.07)] ${
                  i % 2 === 1 ? 'bg-[rgba(148,163,184,0.04)]' : ''
                }`}
              >
                {columns.map((c) => (
                  <td
                    key={c.key}
                    className={`px-4 py-2.5 align-middle text-[var(--text)] ${c.className ?? ''}`}
                    title={c.titleOf?.(row)}
                  >
                    {c.render(row)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

// ---- EmptyState（icon 容器 + 标题 + 引导 hint + action，cortex AppEmpty 模式）----

export function EmptyState(props: {
  icon?: IconName;
  title: string;
  hint?: string;
  action?: ReactNode;
  testId?: string;
}) {
  return (
    <div
      className="flex flex-col items-center justify-center px-5 py-11 text-center"
      data-testid={props.testId ?? 'empty-state'}
    >
      <div className="mb-3 flex h-[52px] w-[52px] items-center justify-center rounded-[var(--radius)] border border-[rgba(56,189,248,0.18)] bg-[var(--accent-dim)] text-[var(--accent)] opacity-80">
        <Icon name={props.icon ?? 'inbox'} size={26} />
      </div>
      <div className="text-sm font-semibold text-[var(--text-h)]">{props.title}</div>
      {props.hint ? (
        <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">{props.hint}</div>
      ) : null}
      {props.action ? <div className="mt-3.5 flex gap-2.5">{props.action}</div> : null}
    </div>
  );
}

// ---- TableSkeleton（加载态：4 行脉冲灰条）----

export function TableSkeleton(props: { rows?: number }) {
  const n = props.rows ?? 4;
  return (
    <div data-testid="table-skeleton" aria-label="加载中">
      {Array.from({ length: n }, (_, i) => (
        <div
          key={i}
          className="m-3 flex items-center gap-4 rounded-[var(--radius-sm)] bg-[rgba(148,163,184,0.08)]"
          style={{ height: 36, opacity: 1 - i * 0.18, animation: 'pulse 1.5s ease-in-out infinite' }}
        />
      ))}
    </div>
  );
}

// ---- Pagination（恒渲染靠右；sizes + 页码窗口；pageSize 变化回第一页）----

export function Pagination(props: {
  total: number;
  page: number;
  pageSize: number;
  onPageChange(p: number): void;
  onPageSizeChange(s: number): void;
}) {
  const sizes = [10, 20, 50, 100];
  const pages = Math.max(1, Math.ceil(props.total / props.pageSize));
  const win = pageWindow(props.page, pages);
  return (
    <nav
      className="mt-3.5 flex flex-shrink-0 items-center justify-end gap-3 px-1 text-xs text-[var(--muted)]"
      data-testid="pagination"
    >
      <span>共 {props.total} 条</span>
      <select
        className="form-control w-auto py-1"
        value={props.pageSize}
        aria-label="每页条数"
        onChange={(e) => {
          props.onPageSizeChange(Number(e.target.value));
          if (props.page !== 1) props.onPageChange(1);
        }}
      >
        {sizes.map((s) => (
          <option key={s} value={s}>
            {s} 条/页
          </option>
        ))}
      </select>
      <div className="flex items-center gap-1">
        <PagerBtn disabled={props.page <= 1} onClick={() => props.onPageChange(props.page - 1)} label="上一页">
          <Icon name="chevron-left" size={14} />
        </PagerBtn>
        {win.map((p, i) =>
          p === 0 ? (
            <span key={`e${i}`} className="px-1">
              …
            </span>
          ) : (
            <button
              key={p}
              type="button"
              aria-label={`第 ${p} 页`}
              aria-current={p === props.page ? 'page' : undefined}
              className={`min-w-7 cursor-pointer rounded-[var(--radius-sm)] px-1.5 py-1 ${
                p === props.page
                  ? 'bg-[var(--accent-dim)] text-[var(--accent)]'
                  : 'hover:bg-[rgba(56,189,248,0.1)]'
              }`}
              onClick={() => props.onPageChange(p)}
            >
              {p}
            </button>
          ),
        )}
        <PagerBtn disabled={props.page >= pages} onClick={() => props.onPageChange(props.page + 1)} label="下一页">
          <Icon name="chevron-right" size={14} />
        </PagerBtn>
      </div>
    </nav>
  );
}

function PagerBtn(props: { disabled?: boolean; label: string; onClick(): void; children: ReactNode }) {
  return (
    <button
      type="button"
      aria-label={props.label}
      disabled={props.disabled}
      className="cursor-pointer rounded-[var(--radius-sm)] p-1 hover:bg-[rgba(56,189,248,0.1)] disabled:cursor-not-allowed disabled:opacity-40"
      onClick={props.onClick}
    >
      {props.children}
    </button>
  );
}

/** 页码窗口：首尾恒在，当前 ±1，间隙以 0 占位出省略号。 */
function pageWindow(page: number, pages: number): number[] {
  if (pages <= 7) return Array.from({ length: pages }, (_, i) => i + 1);
  const set = new Set<number>([1, pages, page - 1, page, page + 1]);
  const sorted = [...set].filter((p) => p >= 1 && p <= pages).sort((a, b) => a - b);
  const out: number[] = [];
  sorted.forEach((p, i) => {
    const prev = sorted[i - 1];
    if (i > 0 && prev !== undefined && p - prev > 1) out.push(0);
    out.push(p);
  });
  return out;
}

// ---- 客户端分页 hook（页面侧：keyword 变化回第一页）----

export function useClientPage<T>(rows: T[], pageSizeDefault = 20) {
  const [page, setPage] = useState(1);
  const [pageSize, setPageSizeRaw] = useState(pageSizeDefault);
  const total = rows.length;
  const pageRows = rows.slice((page - 1) * pageSize, page * pageSize);
  return {
    page,
    pageSize,
    total,
    pageRows,
    setPage,
    setPageSize(s: number) {
      setPageSizeRaw(s);
      setPage(1);
    },
    /** 搜索词变化时调用：回第一页 */
    reset() {
      setPage(1);
    },
  };
}
