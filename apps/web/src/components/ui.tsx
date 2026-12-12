// 管理页基础组件（A1 Task 5.1）：弹窗、表单字段、错误条、空态、加载态。
// 无 UI 组件库（spec §7 约定），样式对齐现有页面语言：Tailwind 4 任意值 +
// index.css 既有类（form-control / field-label / btn-primary / main-header）。
import type { ReactNode } from 'react';

/** 模态弹窗：fixed 遮罩 + 卡片（card 底 + 发丝边 + 车削阴影，同 AccountPage 表单卡）。
 * 头/尾发丝线分隔（v2 第六节弹框规范）：标题区 border-b、操作区 border-t，边界明确。 */
export function Modal(props: {
  open: boolean;
  title: string;
  onClose(): void;
  children: ReactNode;
  footer?: ReactNode;
}) {
  if (!props.open) return null;
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4"
      data-testid="modal-overlay"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) props.onClose();
      }}
    >
      <div
        role="dialog"
        aria-label={props.title}
        className="max-h-[85vh] w-full max-w-lg overflow-y-auto rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] p-6 [box-shadow:var(--shadow-sm),var(--edge-hi)]"
      >
        {/* 头部发丝线：标题区与内容区明确边界 */}
        <div className="mb-4 flex items-center justify-between border-b border-[var(--border)] pb-3.5">
          <h3 className="text-base font-semibold text-[var(--text-h)]">{props.title}</h3>
          <button
            type="button"
            className="cursor-pointer rounded px-2 text-lg leading-none text-[var(--muted)] hover:text-[var(--text-h)]"
            aria-label="关闭"
            onClick={props.onClose}
          >
            ×
          </button>
        </div>
        {props.children}
        {props.footer ? (
          /* 尾部发丝线：内容区与操作区明确边界 */
          <div className="mt-5 flex justify-end gap-3 border-t border-[var(--border)] pt-3.5">
            {props.footer}
          </div>
        ) : null}
      </div>
    </div>
  );
}

/** 表单字段：label + 控件 + 可选说明。 */
export function Field(props: { label: string; htmlFor?: string; hint?: string; children: ReactNode }) {
  return (
    <div className="space-y-1.5">
      <label className="field-label" htmlFor={props.htmlFor}>
        {props.label}
      </label>
      {props.children}
      {props.hint ? <p className="text-sm leading-normal text-[var(--muted)]">{props.hint}</p> : null}
    </div>
  );
}

/** 错误条：危险操作红系语言（对齐 AccountPage 退出登录按钮的 danger 语言）。 */
export function ErrorBanner(props: { message: string | null }) {
  if (!props.message) return null;
  return (
    <div
      role="alert"
      data-testid="error-banner"
      className="rounded-[var(--radius-sm)] border border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] px-4 py-2.5 text-sm text-[var(--error)]"
    >
      {props.message}
    </div>
  );
}

/** 列表空态 / 加载态占位。 */
export function ListPlaceholder(props: { loading: boolean; empty: boolean; emptyText: string }) {
  if (props.loading) {
    return <div className="px-2 py-6 text-sm text-[var(--muted)]">加载中…</div>;
  }
  if (props.empty) {
    return <div className="px-2 py-6 text-sm text-[var(--muted)]">{props.emptyText}</div>;
  }
  return null;
}

/** 信息提示（v2 第六节 AppInfoTip 对应物）： ⓘ 图标 + 原生 title 悬浮说明，无新依赖。 */
export function InfoTip(props: { text: string }) {
  return (
    <span
      className="inline-flex size-4 cursor-help items-center justify-center rounded-full border border-[var(--border)] text-[10px] leading-none text-[var(--muted)]"
      title={props.text}
      aria-label={props.text}
      tabIndex={0}
    >
      i
    </span>
  );
}
