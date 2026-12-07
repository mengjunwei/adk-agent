import { useEffect, useState } from 'react';

/**
 * 思考旁注流式形态（对齐 cortex ThinkingCard）：一行"正在思考"渐变流动文字 +
 * 实时秒数，默认收起、点击展开；刻意低视觉重量（思考是可忽略的旁注，不抢正文）。
 * 仅流式期存活——完成后 thinking 并入 assistant 消息 details（MessageBubble）。
 */
export function ThinkingNote(props: { text: string }) {
  const { text } = props;
  const [expanded, setExpanded] = useState(false);
  // 实时秒数：挂载即思考开始，每秒刷新（运行中语义用「Ns」，无完成态文案）
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const startedAt = Date.now();
    const timer = setInterval(() => {
      setElapsed(Math.floor((Date.now() - startedAt) / 1000));
    }, 1000);
    return () => clearInterval(timer);
  }, []);
  return (
    <div className="thinking-note max-w-[88%] cursor-pointer select-none" onClick={() => setExpanded((v) => !v)}>
      <div className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <span className={`text-[10px] ${expanded ? 'rotate-0' : '-rotate-90'} chevron-quiet ${expanded ? 'expanded' : ''} inline-block transition-transform`}>
          ▾
        </span>
        <span className="gradient-text font-semibold">正在思考</span>
        {elapsed >= 1 ? <span className="text-[11px] opacity-75">{elapsed}s</span> : null}
      </div>
      {expanded && text ? (
        <pre className="mt-1 max-h-[320px] overflow-y-auto whitespace-pre-wrap break-words rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-3 py-2 font-mono text-xs leading-relaxed text-[var(--muted)]">
          {text}
        </pre>
      ) : null}
    </div>
  );
}
