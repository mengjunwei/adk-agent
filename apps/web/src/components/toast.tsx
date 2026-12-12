// 四色轻量反馈 toast（cortex 模式 6 / v2 第六节 message 四色语义）：
// success / warning / error / info，模块级外部 store + ToastHost 渲染（无新依赖）。
// 用法：toast.success('已创建') / toast.error('删除失败')；2.8s 自动消失，右下角堆叠。
// 六管理页变更操作成功路径统一接 toast.success（此前静默）。
import { useSyncExternalStore } from 'react';

export type ToastKind = 'success' | 'warning' | 'error' | 'info';

export interface ToastItem {
  id: number;
  kind: ToastKind;
  text: string;
}

const TOAST_TTL_MS = 2800;

let items: ToastItem[] = [];
let nextId = 1;
const listeners = new Set<() => void>();
const timers = new Map<number, ReturnType<typeof setTimeout>>();

function emit(): void {
  for (const l of listeners) l();
}

function push(kind: ToastKind, text: string): void {
  const item: ToastItem = { id: nextId++, kind, text };
  items = [...items, item];
  emit();
  timers.set(
    item.id,
    setTimeout(() => {
      timers.delete(item.id);
      items = items.filter((t) => t.id !== item.id);
      emit();
    }, TOAST_TTL_MS),
  );
}

/** 测试辅助：立即清空全部 toast（含未触发定时器）。 */
export function clearToasts(): void {
  for (const t of timers.values()) clearTimeout(t);
  timers.clear();
  items = [];
  emit();
}

export const toast = {
  success: (text: string): void => push('success', text),
  warning: (text: string): void => push('warning', text),
  error: (text: string): void => push('error', text),
  info: (text: string): void => push('info', text),
};

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot(): ToastItem[] {
  return items;
}

// 四色语义映射主题变量：success=--done / warning=--warn / error=--error / info=--accent
const KIND_STYLE: Record<ToastKind, { border: string; bg: string; fg: string; label: string }> = {
  success: {
    border: 'var(--done)',
    bg: 'var(--done-dim)',
    fg: 'var(--done)',
    label: '成功',
  },
  warning: {
    border: 'var(--warn)',
    bg: 'rgba(234, 88, 12, 0.08)',
    fg: 'var(--warn)',
    label: '注意',
  },
  error: {
    border: 'var(--error)',
    bg: 'var(--error-dim)',
    fg: 'var(--error)',
    label: '错误',
  },
  info: {
    border: 'var(--accent)',
    bg: 'var(--accent-dim)',
    fg: 'var(--accent)',
    label: '提示',
  },
};

/** 全局 toast 渲染宿主：挂应用壳外层（main.tsx MeProvider 内层），fixed 右下角堆叠。 */
export function ToastHost() {
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  if (snapshot.length === 0) return null;
  return (
    <div
      className="pointer-events-none fixed bottom-5 right-5 z-[60] flex flex-col gap-2"
      data-testid="toast-host"
    >
      {snapshot.map((t) => {
        const s = KIND_STYLE[t.kind];
        return (
          <div
            key={t.id}
            role="status"
            data-testid={`toast-${t.kind}`}
            className="pointer-events-auto flex items-center gap-2.5 rounded-[var(--radius-sm)] border px-4 py-2.5 text-sm [box-shadow:var(--shadow-sm)]"
            style={{ borderColor: s.border, background: s.bg, color: s.fg }}
          >
            <span className="font-mono text-[10px] opacity-80">{s.label}</span>
            <span>{t.text}</span>
          </div>
        );
      })}
    </div>
  );
}
