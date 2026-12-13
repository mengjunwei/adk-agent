// 反馈组件组（FE1b 草稿）：toast store + Toaster 容器 + ConfirmDialog。
// toast 同 meStore 模式：模块级 store + useSyncExternalStore，无新依赖。
import { useSyncExternalStore } from 'react';
import { Icon } from './feIcons';
import { Modal } from './ui';

// ---- toast store ----

export interface ToastItem {
  id: number;
  kind: 'success' | 'error';
  message: string;
}

let toasts: ToastItem[] = [];
const listeners = new Set<() => void>();
let seq = 0;

function emit() {
  for (const l of listeners) l();
}

function push(kind: ToastItem['kind'], message: string) {
  const id = ++seq;
  toasts = [...toasts, { id, kind, message }];
  emit();
  setTimeout(() => {
    toasts = toasts.filter((t) => t.id !== id);
    emit();
  }, kind === 'error' ? 4000 : 2500);
}

export const toast = {
  success(message: string) {
    push('success', message);
  },
  error(message: string) {
    push('error', message);
  },
};

/** 测试复位（toast store 模块级，用例间防泄漏）。 */
export function resetToasts(): void {
  toasts = [];
  emit();
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => listeners.delete(l);
}

/** 容器：AppShell 挂一次 <Toaster/>；顶部居中 fixed，测试断言 text 即可。 */
export function Toaster() {
  const items = useSyncExternalStore(subscribe, () => toasts, () => toasts);
  if (items.length === 0) return null;
  return (
    <div
      className="fixed left-1/2 top-4 z-[60] flex -translate-x-1/2 flex-col items-center gap-2"
      data-testid="toaster"
    >
      {items.map((t) => (
        <div
          key={t.id}
          role="status"
          data-testid={`toast-${t.kind}`}
          className={`flex items-center gap-2 rounded-[var(--radius)] border px-4 py-2 text-sm shadow-[var(--shadow)] backdrop-blur ${
            t.kind === 'success'
              ? 'border-[rgba(52,211,153,0.35)] bg-[rgba(13,23,20,0.9)] text-[var(--done)]'
              : 'border-[rgba(248,113,113,0.4)] bg-[rgba(26,14,14,0.9)] text-[var(--error)]'
          }`}
        >
          <Icon name={t.kind === 'success' ? 'shield' : 'x'} size={14} />
          {t.message}
        </div>
      ))}
    </div>
  );
}

// ---- ConfirmDialog（危险操作确认：后果说明文案 + 红/主色确认钮，cortex ElMessageBox 模式）----
// 复用既有 Modal（@/components/ui）；取消钮复用既有 .btn-plain，确认钮 .btn-danger/.btn-primary。

export function ConfirmDialog(props: {
  open: boolean;
  title: string;
  /** 后果说明（写清不可恢复性与连带影响） */
  message: string;
  confirmText?: string;
  danger?: boolean;
  submitting?: boolean;
  onConfirm(): void;
  onClose(): void;
}) {
  return (
    <Modal
      open={props.open}
      title={props.title}
      onClose={props.onClose}
      footer={
        <>
          <button type="button" className="btn-plain" onClick={props.onClose}>
            取消
          </button>
          <button
            type="button"
            className={props.danger ? 'btn-danger' : 'btn-primary'}
            disabled={props.submitting}
            onClick={props.onConfirm}
          >
            {props.submitting ? '处理中…' : (props.confirmText ?? '确认')}
          </button>
        </>
      }
    >
      <p className="text-sm leading-6 text-[var(--text)]">{props.message}</p>
    </Modal>
  );
}
