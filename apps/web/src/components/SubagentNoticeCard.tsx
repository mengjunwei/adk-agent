// 子代理通知卡（对齐 cortex ChildAgentCard 形态：名称 + 状态徽标 + 正文区）：
// notice run 以 user 角色落库的生命周期通知行（前缀见 utils/subagentNotice），
// 识别后改渲染为左侧专用状态卡——绝不进右侧用户气泡（用户实测截图批评的
// "子代理的渲染在右边"根治）。色彩全走主题令牌（--doing/--done/--error/--muted），
// 双主题自动适配。
import { useState } from 'react';
import type { SubagentNotice } from '@/utils/subagentNotice';

/** 状态徽标映射（对齐 SubagentCard 的 STATUS_META 口径；未知值兜灰、协议前向兼容）：
 * started/queued=进行中系（运行中/排队中），completed=已完成，failed=失败。 */
const STATUS_META: Record<string, { label: string; badge: string }> = {
  started: { label: '运行中', badge: 'bg-[var(--doing)]' },
  queued: { label: '排队中', badge: 'bg-[var(--muted)]' },
  completed: { label: '已完成', badge: 'bg-[var(--done)]' },
  failed: { label: '失败', badge: 'bg-[var(--error)]' },
};

/** 正文折叠阈值：completed 报告常为全文落库（真机数千字），超长默认折叠防刷屏。 */
const BODY_FOLD = 400;

/** 子代理通知卡：左侧状态卡（头部行：名称 + 状态徽标 pill + run 短码；正文区：
 * 长文折叠展开）。纯展示组件，无业务状态（折叠态除外）。 */
export function SubagentNoticeCard(props: { notice: SubagentNotice }) {
  const { notice } = props;
  const [expanded, setExpanded] = useState(false);
  const meta = STATUS_META[notice.status] ?? {
    label: notice.status,
    badge: 'bg-[var(--muted)]',
  };
  const body = notice.body.trim();
  const foldable = body.length > BODY_FOLD;
  const shown = foldable && !expanded ? body.slice(0, BODY_FOLD) : body;
  return (
    <div className="flex justify-start py-2" data-testid="subagent-notice">
      <div className="w-fit max-w-[88%] rounded-[var(--radius)] border border-[var(--assistant-border)] bg-[var(--assistant-bg)] px-[18px] py-3 text-sm [box-shadow:var(--shadow-sm)]">
        <div className="flex flex-wrap items-center gap-2">
          <span
            className="font-medium text-[var(--text)]"
            title={`子代理实例 ${notice.agentId}`}
          >
            子代理 {notice.name}
          </span>
          <span
            data-testid="subagent-notice-status"
            className={`rounded px-1.5 py-0.5 text-xs text-white ${meta.badge}`}
          >
            {meta.label}
          </span>
          <span
            className="font-mono text-xs tabular-nums text-[var(--muted)]"
            title={`关联 run ${notice.runId}`}
          >
            run {notice.runId.slice(0, 8)}
          </span>
        </div>
        {body ? (
          <div
            className="mt-2 whitespace-pre-wrap break-words border-t border-[var(--border)] pt-2 text-xs leading-relaxed text-[var(--muted-light)]"
            data-testid="subagent-notice-body"
          >
            {shown}
            {foldable && !expanded ? '…' : null}
            {foldable ? (
              <button
                type="button"
                data-testid="subagent-notice-toggle"
                className="mt-1 block text-xs text-[var(--accent)]"
                onClick={() => setExpanded(!expanded)}
              >
                {expanded ? '收起' : `展开全文（${body.length} 字）`}
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}
