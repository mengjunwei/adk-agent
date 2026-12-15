// 管理页统一空态（批5-4 空态重构）：单列居中——图标 → 标题 → 说明一至两行 → CTA。
// 废除旧版「左漂文字块 + 中间图标」割裂构图；variant 区分「无数据」（inbox 等语义图标）
// 与「筛选无匹配」（search 图标 + 无 CTA）两种文案形态。
import type { ReactNode } from 'react';
import { Icon, type IconName } from './feIcons';

export function EmptyState(props: {
  icon?: IconName;
  title: ReactNode;
  /** 一至两行说明（继承居中；超长自行截断） */
  hint?: ReactNode;
  /** CTA（无数据态的建单入口；筛选无匹配态不传） */
  action?: ReactNode;
  /** no-data=真空数据（默认）；no-match=筛选/关键词无匹配 */
  variant?: 'no-data' | 'no-match';
  testId?: string;
}) {
  const icon: IconName = props.icon ?? (props.variant === 'no-match' ? 'search' : 'inbox');
  return (
    <div
      className="flex flex-col items-center justify-center px-5 py-14 text-center"
      data-testid={props.testId ?? 'empty-state'}
    >
      <div className="mb-4 flex h-[60px] w-[60px] items-center justify-center rounded-full border border-[rgba(56,189,248,0.18)] bg-[var(--accent-dim)] text-[var(--accent)]">
        <Icon name={icon} size={26} />
      </div>
      <div className="text-[15px] font-semibold text-[var(--text-h)]">{props.title}</div>
      {props.hint ? (
        <div className="mt-1.5 max-w-[360px] text-xs leading-6 text-[var(--muted)]">{props.hint}</div>
      ) : null}
      {props.action ? <div className="mt-4">{props.action}</div> : null}
    </div>
  );
}
