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
      className="border-t border-slate-200 bg-surface p-3"
      onSubmit={(e) => {
        e.preventDefault();
        submit(props.running ? 'steer' : 'send');
      }}
    >
      <div className="flex items-end gap-2">
        <textarea
          aria-label="消息输入框"
          className="max-h-40 min-h-[44px] flex-1 resize-y rounded-md border border-slate-300 px-3 py-2"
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
              className="rounded-md bg-red-500 px-4 py-2 text-white"
              onClick={props.onCancel}
            >
              打断
            </button>
            <button
              type="submit"
              disabled={props.disabled || text.trim().length === 0}
              className="rounded-md border border-brand-500 px-4 py-2 text-brand-700 disabled:opacity-50"
            >
              插入指示
            </button>
          </>
        ) : (
          <button
            type="submit"
            disabled={props.disabled || text.trim().length === 0}
            className="rounded-md bg-brand-500 px-6 py-2 text-white disabled:opacity-50"
          >
            发送
          </button>
        )}
      </div>
    </form>
  );
}
