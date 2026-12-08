/**
 * 上下文容量面板（参照实现形态）：总量条（k 缩写"4.3k/200k（2%）"）+ 七桶
 * 分解彩色占比行（消息/MCP 工具/系统工具/技能/系统提示词/工具提示词/其他）。
 *
 * 两套口径并存：总量条 used/window 是 provider usage 的 token 占用；分项行
 * breakdown 是请求前本地测量的字符占比（后端 context_breakdown 模块）。breakdown
 * 缺席（空数组/undefined——旧会话回放、测量缺席）时只显总量条（降级不空转）。
 */
export interface UsageBreakdownItem {
  /** 后端稳定桶 key（wire ContextBreakdownItem.source 同源） */
  source: string;
  chars: number;
}

/** 七桶中文文案与配色（前端展示层映射；未知 source 兜底归"其他"）。 */
const BUCKET_META: Record<string, { label: string; color: string }> = {
  messages: { label: '消息', color: '#3b82f6' },
  mcp_tool_schemas: { label: 'MCP 工具', color: '#8b5cf6' },
  system_tool_schemas: { label: '系统工具', color: '#06b6d4' },
  skills: { label: '技能', color: '#10b981' },
  system_prompt: { label: '系统提示词', color: '#f59e0b' },
  tool_prompt: { label: '工具提示词', color: '#ef4444' },
  meta_user_context: { label: '其他', color: '#6b7280' },
};
const OTHER_META = { label: '其他', color: '#6b7280' };

/** k 缩写（用户裁定形态"62k/1000k（6%）"）：≥1k 一位小数，整数千/百万不带尾零。 */
export function fmtCompact(n: number): string {
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}m`;
  }
  if (n >= 1_000) {
    const k = n / 1_000;
    return `${Number.isInteger(k) ? k : k.toFixed(1)}k`;
  }
  return `${n}`;
}

export function UsageBar(props: {
  usage: { used: number; window: number; breakdown?: UsageBreakdownItem[] } | null;
}) {
  if (!props.usage) return null;
  const { used, window, breakdown } = props.usage;
  const percent = window > 0 ? Math.min(100, Math.round((used / window) * 100)) : 0;
  // 分项行：非零桶按占比渲染（字符占比，分母 = 七桶合计）；空数组/缺席 → 只显总量条
  const items = (breakdown ?? []).filter((b) => b.chars > 0);
  const totalChars = items.reduce((sum, b) => sum + b.chars, 0);
  const rows =
    totalChars > 0
      ? items.map((b) => {
          const meta = BUCKET_META[b.source] ?? OTHER_META;
          return { ...meta, share: Math.round((b.chars / totalChars) * 100) };
        })
      : [];
  return (
    <div className="flex w-56 flex-col gap-1" title="上下文容量（token 用量 + 字符分解）">
      <div className="flex items-center gap-2">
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
          {fmtCompact(used)}/{fmtCompact(window)}（{percent}%）
        </span>
      </div>
      {rows.length > 0 && (
        <div
          className="flex flex-wrap items-center gap-x-2 gap-y-0.5"
          data-testid="usage-breakdown"
        >
          {rows.map((r) => (
            <span
              key={r.label}
              className="flex items-center gap-1 text-[10px] leading-none text-[var(--muted)]"
            >
              <span
                aria-hidden
                className="inline-block h-1.5 w-1.5 rounded-full"
                style={{ backgroundColor: r.color }}
              />
              {r.label}
              <span className="font-mono tabular-nums">{r.share}%</span>
            </span>
          ))}
        </div>
      )}
    </div>
  );
}
