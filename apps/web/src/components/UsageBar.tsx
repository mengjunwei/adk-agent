/**
 * 上下文容量面板（参照实现形态）：总量条（k 缩写"4.3k/200k（2%）"）+ 七桶
 * 分解彩色占比行（消息/MCP 工具/系统工具/技能/系统提示词/工具提示词/其他）。
 *
 * 两套口径并存：总量条 used/window 是 provider usage 的 token 占用；分项行
 * breakdown 是请求前本地测量的字符占比（后端 context_breakdown 模块）。breakdown
 * 缺席（空数组/undefined——旧会话回放、测量缺席）时只显总量条（降级不空转）。
 */
import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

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
  if (n >= 999_950) {
    // 一位小数 round 进位守卫：999_950 级输入按 k 口径必然量化成 "1000.0k"
    //（进位后带尾零的丑形态）——按已进位口径显 "1m"（整数阈值比较无浮点边界）
    return '1m';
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
  return <UsagePanelBody usage={props.usage} inline />;
}

/** 分解派生（面板体/圆环面板共用）：非零桶按字符占比渲染；空数组/缺席 → 空数组。 */
function deriveRows(breakdown?: UsageBreakdownItem[]) {
  const items = (breakdown ?? []).filter((b) => b.chars > 0);
  const totalChars = items.reduce((sum, b) => sum + b.chars, 0);
  return totalChars > 0
    ? items.map((b) => {
        const meta = BUCKET_META[b.source] ?? OTHER_META;
        return { ...meta, source: b.source, share: Math.round((b.chars / totalChars) * 100) };
      })
    : [];
}

/** 面板体（标题行 + 分解进度条 + 来源明细行；参照实现 ctx-panel 形态）。
 * inline=true 时为顶栏内联形态（无面板壳），false 为悬浮面板壳。 */
function UsagePanelBody(props: {
  usage: { used: number; window: number; breakdown?: UsageBreakdownItem[] };
  inline: boolean;
}) {
  const { used, window, breakdown } = props.usage;
  const rows = deriveRows(breakdown);
  const percent = window > 0 ? Math.min(100, Math.round((used / window) * 100)) : 0;
  const nums = `${fmtCompact(used)}/${fmtCompact(window)}（${percent}%）`;
  const body = (
    <>
      <div
        className="flex items-center justify-between gap-3"
        role="progressbar"
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-label="上下文容量"
      >
        <span className="text-xs font-semibold text-[var(--text)]">上下文容量</span>
        <span className="font-mono text-xs tabular-nums text-[var(--muted)]">{nums}</span>
      </div>
      {/* 描述行（逆向 ZCode i18n chat.contextUsageDescription 同文案） */}
      <p className="text-[10px] leading-relaxed text-[var(--muted-light)]">
        提示词、工具调用和回复都会共享上下文窗口。
      </p>
      {rows.length > 0 && (
        <div
          className="flex h-1.5 w-full overflow-hidden rounded-full"
          data-testid="usage-breakdown-bar"
        >
          {rows.map((r) => (
            <span key={r.source} className="h-full" style={{ width: `${r.share}%`, backgroundColor: r.color }} />
          ))}
        </div>
      )}
      {rows.length > 0 && (
        <div className="flex flex-col gap-1" data-testid="usage-breakdown">
          {rows.map((r) => (
            <div key={r.source} className="flex items-center gap-1.5 text-[10px] leading-none text-[var(--muted)]">
              <span aria-hidden className="inline-block h-1.5 w-1.5 rounded-full" style={{ backgroundColor: r.color }} />
              {r.label}
              <span className="ml-auto font-mono tabular-nums">{r.share}%</span>
            </div>
          ))}
        </div>
      )}
    </>
  );
  if (props.inline) {
    return (
      <div className="flex w-56 flex-col gap-1" title="上下文容量（token 用量 + 字符分解）">
        {body}
      </div>
    );
  }
  return (
    <div
      data-testid="usage-panel"
      className="flex w-64 flex-col gap-2 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] p-3 shadow-[var(--shadow-md,0_4px_12px_rgba(0,0,0,0.15))]"
    >
      {body}
    </div>
  );
}

/** composer 圆环指示器（参照实现 chat-context-usage-trigger：28px 幽灵图标钮内
 * 14px 圆环——底环 25% 透明、已用弧 70% 透明，弧长≈已用量比例），接近阈值
 * （>90%）转警示色；悬停弹出「上下文容量」面板。挂 composer 工具行右组（发送钮
 * 左侧，与参照实现同位）。
 * 面板定位：参照实现用 tooltip popper（挂 body 层由定位引擎计算）——CSS
 * absolute 在 composer 嵌套容器里基准失控（面板飞出界面外，真机乱飘实证），
 * 等价方案 = createPortal 到 body + fixed 按圆环 rect 实测定位（面板右缘贴
 * 圆环右缘、底缘贴圆环顶缘上方 8px），hover 受控显隐（150ms 延迟关防间隙
 * 闪烁，面板内悬停保持）。 */
export function UsageIndicator(props: {
  usage: { used: number; window: number; breakdown?: UsageBreakdownItem[] } | null;
}) {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const anchorRef = useRef<HTMLButtonElement | null>(null);
  const closeTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(closeTimer.current), []);
  const show = () => {
    window.clearTimeout(closeTimer.current);
    const rect = anchorRef.current?.getBoundingClientRect();
    if (rect) setPos({ left: Math.max(8, rect.right - 256), top: rect.top - 8 });
    setOpen(true);
  };
  const hideDelayed = () => {
    window.clearTimeout(closeTimer.current);
    closeTimer.current = window.setTimeout(() => setOpen(false), 150);
  };
  if (!props.usage) return null;
  const { used, window: win } = props.usage;
  const percent = win > 0 ? Math.min(100, (used / win) * 100) : 0;
  const near = percent > 90;
  return (
    <>
      <button
        type="button"
        ref={anchorRef}
        data-testid="usage-indicator"
        aria-label={`上下文已用 ${fmtCompact(used)} / 总量 ${fmtCompact(win)}`}
        title="上下文已用"
        className={`inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[8px] transition-colors hover:bg-[var(--hover)] [&_svg]:size-3.5 ${
          near ? 'text-[var(--doing)]' : 'text-[var(--muted)]'
        }`}
        onMouseEnter={show}
        onMouseLeave={hideDelayed}
      >
        {/* 参照实现圆环：底环 25% 透明 + 已用弧 70% 透明（r=10 / 描边 4） */}
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <circle cx="12" cy="12" r="10" fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="4" />
          <circle
            cx="12"
            cy="12"
            r="10"
            fill="none"
            stroke="currentColor"
            strokeOpacity="0.7"
            strokeWidth="4"
            strokeLinecap="round"
            strokeDasharray="62.83 62.83"
            strokeDashoffset={`${62.83 * (1 - percent / 100)}`}
            style={{ transform: 'rotate(-90deg)', transformOrigin: 'center' }}
          />
        </svg>
      </button>
      {open && pos
        ? createPortal(
            <div
              data-testid="usage-panel"
              className="fixed z-50"
              style={{ left: pos.left, top: pos.top, transform: 'translateY(-100%)' }}
              onMouseEnter={() => window.clearTimeout(closeTimer.current)}
              onMouseLeave={hideDelayed}
            >
              <UsagePanelBody usage={props.usage} inline={false} />
            </div>,
            document.body,
          )
        : null}
    </>
  );
}
