import { useState } from 'react';

export interface ComposerProps {
  running: boolean;
  disabled?: boolean;
  onSend(text: string): void;
  onSteer(text: string): void;
  onCancel(): void;
}

export function Composer(props: ComposerProps) {
  const [text, setText] = useState('');
  const submit = (mode: 'send' | 'steer') => {
    if (text.trim().length === 0) return;
    if (mode === 'send') props.onSend(text.trim());
    else props.onSteer(text.trim());
    setText('');
  };
  return (
    <form
      className="flex shrink-0 flex-col gap-2.5 border-t border-[var(--border)] bg-[image:var(--input-area-bg)] px-5 py-3.5"
      onSubmit={(e) => {
        e.preventDefault();
        submit(props.running ? 'steer' : 'send');
      }}
    >
      <div className="flex items-end gap-2">
        <textarea
          aria-label="消息输入框"
          className="max-h-40 min-h-[44px] flex-1 resize-y rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-3 py-2 text-sm text-[var(--text)] outline-none transition-[border-color] focus:border-[var(--accent)]"
          rows={2}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            // Enter 发送、Shift+Enter 换行；IME 组合期 Enter 是候选词确认，不触发
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              submit(props.running ? 'steer' : 'send');
            }
          }}
          placeholder={
            props.running ? '运行中：可输入指示调整方向，或点击打断' : '输入消息，Enter 发送'
          }
        />
        {props.running ? (
          <>
            <button
              type="button"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] px-4 py-2 text-sm font-medium text-[var(--error)] transition-colors hover:border-[var(--error)] hover:bg-[rgba(248,113,113,0.14)]"
              onClick={props.onCancel}
            >
              打断
            </button>
            <button
              type="submit"
              disabled={props.disabled || text.trim().length === 0}
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(56,189,248,0.35)] bg-[rgba(56,189,248,0.08)] px-4 py-2 text-sm font-medium text-[var(--accent)] transition-colors hover:border-[var(--accent)] hover:bg-[rgba(56,189,248,0.14)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              插入指示
            </button>
          </>
        ) : (
          <button
            type="submit"
            disabled={props.disabled || text.trim().length === 0}
            className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(2,99,159,0.8)] [background-image:linear-gradient(180deg,#0a8fd0_0%,#02639f_100%)] px-6 py-2 text-sm font-medium text-white shadow-[inset_0_1px_0_rgba(255,255,255,0.22),0_1px_3px_rgba(2,6,12,0.5)] transition-all hover:[background-image:linear-gradient(180deg,#12a3e8_0%,#0374bd_100%)] hover:shadow-[inset_0_1px_0_rgba(255,255,255,0.26),0_2px_12px_rgba(2,6,12,0.55)] disabled:cursor-not-allowed disabled:opacity-50"
          >
            发送
          </button>
        )}
      </div>
    </form>
  );
}
