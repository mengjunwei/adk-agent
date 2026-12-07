/** 上下文 token 用量条：百分比 + used/window 文案；usage 为 null 不渲染。 */
export function UsageBar(props: { usage: { used: number; window: number } | null }) {
  if (!props.usage) return null;
  const { used, window } = props.usage;
  const percent = window > 0 ? Math.min(100, Math.round((used / window) * 100)) : 0;
  return (
    <div className="flex w-48 items-center gap-2" title="上下文 token 用量">
      <div
        role="progressbar"
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
        className="h-1.5 flex-1 overflow-hidden rounded-full bg-[var(--tool-inset-bg)]"
      >
        <div
          className={percent > 90 ? 'h-full bg-[var(--error)]' : 'h-full bg-[var(--accent)]'}
          style={{ width: `${percent}%` }}
        />
      </div>
      <span className="font-mono text-xs tabular-nums text-[var(--muted)]">
        {used.toLocaleString()} / {window.toLocaleString()}
      </span>
    </div>
  );
}
