//! 任务清单卡（ZCode 逆向规格适配）：write_todos/update_todo 的清单渲染。
//! 逆向契约：行面 = 状态符号 + content（completed 划线弱化、in_progress 高亮
//! 并显 activeForm 进行时文案）+ priority 徽标；头行三态计数（对照 ZCode
//! buildTodoGroups 的 pending/inProgress/completed 计数面）。
import type { TodoItemView } from '@/utils/toolDisplay';

const GLYPH: Record<TodoItemView['status'], string> = {
  pending: '○',
  in_progress: '▶',
  completed: '✓',
};

const GLYPH_CLASS: Record<TodoItemView['status'], string> = {
  pending: 'text-[var(--muted)]',
  in_progress: 'text-[var(--accent)]',
  completed: 'text-[var(--done)]',
};

const PRIORITY_CLASS: Record<string, string> = {
  high: 'text-[var(--error)]',
  medium: 'text-[var(--accent)]',
  low: 'text-[var(--muted)]',
};

export function TodoCard(props: { items: TodoItemView[] }) {
  const { items } = props;
  const done = items.filter((i) => i.status === 'completed').length;
  const active = items.filter((i) => i.status === 'in_progress').length;
  return (
    <div
      className="rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-3 py-2"
      data-testid="todo-card"
    >
      <div
        className="mb-1.5 flex items-center gap-2 text-xs text-[var(--muted)]"
        data-testid="todo-summary"
      >
        <span className="font-medium text-[var(--text-h)]">任务清单</span>
        <span>
          {done}/{items.length} 已完成{active ? ` · 进行中 ${active}` : ''}
        </span>
      </div>
      <ul className="flex flex-col gap-1">
        {items.map((it) => (
          <li
            key={it.id}
            className="flex items-start gap-2 text-sm leading-6"
            data-testid="todo-item"
            data-status={it.status}
          >
            <span aria-hidden className={`shrink-0 font-mono ${GLYPH_CLASS[it.status]}`}>
              {GLYPH[it.status]}
            </span>
            <span className="min-w-0 flex-1">
              <span
                className={
                  it.status === 'completed'
                    ? 'text-[var(--muted)] line-through'
                    : it.status === 'in_progress'
                      ? 'text-[var(--text-h)]'
                      : 'text-[var(--text)]'
                }
              >
                {it.content}
              </span>
              {it.status === 'in_progress' && it.activeForm ? (
                <span
                  className="ml-2 text-xs text-[var(--muted)]"
                  data-testid="todo-active-form"
                >
                  {it.activeForm}
                </span>
              ) : null}
            </span>
            {it.priority ? (
              <span
                className={`shrink-0 text-[10px] leading-6 ${PRIORITY_CLASS[it.priority] ?? 'text-[var(--muted)]'}`}
                data-testid="todo-priority"
              >
                {it.priority}
              </span>
            ) : null}
          </li>
        ))}
      </ul>
    </div>
  );
}
