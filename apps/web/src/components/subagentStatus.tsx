// 子代理状态元数据单源（胶囊组重构批从 SubagentCard.tsx 迁移——独立卡退役后
// 状态图标/七态文案的共享家）：activity 胶囊 Popover 行、分屏面板头、消息流
// 条目等多消费方同源防漂移。
import type { JSX } from 'react';

/** 头部状态图标形态：loader=旋转加载环（运行中）/ check=✓（完成）/
 * error=错误图标（失败）/ dot=状态色圆点（排队/等待/停靠/取消兜底）。 */
export type Glyph = 'loader' | 'check' | 'error' | 'dot';

/** 七态元数据（框架 SubagentStatus::as_str() camelCase 串 → 中文文案 + 色彩 +
 * 图标形态；ts-rs status 为 string——未知值兜灰，协议前向兼容）。条目态文案
 * 弱化为灰字小字（参照来源标注行的 subtle 形态——状态由图标色 + 文字承载）。 */
const STATUS_META: Record<string, { label: string; badge: string; glyph: Glyph }> = {
  queued: { label: '排队中', badge: 'bg-[var(--muted)]', glyph: 'dot' },
  running: { label: '运行中', badge: 'bg-[var(--accent)]', glyph: 'loader' },
  waitingForHuman: { label: '等待人工', badge: 'bg-[var(--doing)]', glyph: 'dot' },
  parked: { label: '已停靠', badge: 'bg-[var(--warn)]', glyph: 'dot' },
  completed: { label: '已完成', badge: 'bg-[var(--done)]', glyph: 'check' },
  failed: { label: '失败', badge: 'bg-[var(--error)]', glyph: 'error' },
  cancelled: { label: '已取消', badge: 'bg-[var(--muted)]', glyph: 'dot' },
};

/** 状态元数据查阅（未知值兜灰直显原串——协议前向兼容）。 */
export function subagentStatusMeta(status: string): { label: string; badge: string; glyph: Glyph } {
  return STATUS_META[status] ?? { label: status, badge: 'bg-[var(--muted)]', glyph: 'dot' as Glyph };
}

/** 头部状态图标（lucide 风格内联 SVG 手绘三形态 + 圆点兜底）：loader=
 * LoaderCircle 开口圆环旋转（motion-safe 门控动画）/ check=对勾 / error=
 * 圆叉；dot 态回落状态色圆点。data-glyph 供测试断言图标语义。 */
export function StatusGlyphIcon(props: { glyph: Glyph; badge: string }): JSX.Element {
  const { glyph, badge } = props;
  if (glyph === 'dot') {
    return (
      <span
        data-testid="subagent-status-icon"
        data-glyph="dot"
        className={`inline-block h-2 w-2 shrink-0 rounded-full ${badge}`}
        aria-hidden="true"
      />
    );
  }
  const color =
    glyph === 'check' ? 'text-[var(--done)]' : glyph === 'error' ? 'text-[var(--error)]' : 'text-[var(--doing)]';
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`mt-0.5 shrink-0 ${color}${glyph === 'loader' ? ' motion-safe:animate-spin' : ''}`}
      aria-hidden="true"
      data-testid="subagent-status-icon"
      data-glyph={glyph}
    >
      {glyph === 'loader' ? (
        <path d="M21 12a9 9 0 1 1-6.219-8.56" />
      ) : glyph === 'check' ? (
        <path d="M20 6 9 17l-5-5" />
      ) : (
        <>
          <circle cx="12" cy="12" r="10" />
          <path d="m15 9-6 6" />
          <path d="m9 9 6 6" />
        </>
      )}
    </svg>
  );
}
