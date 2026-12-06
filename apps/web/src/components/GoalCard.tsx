// goal 状态卡最小 UI（Task 10）：goals 表唯一事实源的只读投影渲染。
// 数据流：GET 回读装载（useGoalSnapshot）+ SSE GoalUpdated 实时刷新（reducer
// goal_updated 分支整体替换快照）——组件零内部状态，快照驱动纯展示。
import type { GoalSnapshot } from '@/api/types';

/** 五态徽标元数据（中文文案 + 色彩区分；ts-rs status 为 string——未知值兜灰）。 */
const STATUS_META: Record<string, { label: string; badge: string }> = {
  active: { label: '进行中', badge: 'bg-brand-500' },
  paused: { label: '已暂停', badge: 'bg-amber-500' },
  blocked: { label: '已阻塞', badge: 'bg-red-500' },
  budget_limited: { label: '预算耗尽', badge: 'bg-orange-500' },
  complete: { label: '已完成', badge: 'bg-emerald-500' },
};

export interface GoalCardProps {
  goal: GoalSnapshot;
  /** 恢复请求在途（PATCH 未返回期间按钮禁用防重复点击）。 */
  busy: boolean;
  /** 恢复回调（PATCH status=active——服务端 resume_goal 续跑；快照刷新走 SSE 推送）。 */
  onResume?(): void;
}

/** goal 状态卡：五态徽标 + 预算进度（无预算隐藏）+ pause_reason 提示条 +
 * 恢复按钮（仅 paused/budget_limited 可见）。 */
export function GoalCard(props: GoalCardProps) {
  const { goal } = props;
  const meta = STATUS_META[goal.status] ?? { label: goal.status, badge: 'bg-slate-400' };
  // bigint（ts-rs 对 i64 的映射）归一 number：运行时 JSON.parse 实为 number，
  // Number() 兜底 bigint 场景（与 reducer 的 context_usage 归一惯例一致）
  const used = Number(goal.tokensUsed);
  const budget = goal.tokenBudget === null ? null : Number(goal.tokenBudget);
  const percent =
    budget !== null && budget > 0 ? Math.min(100, Math.round((used / budget) * 100)) : 0;
  // 恢复入口语义：仅暂停态（审批等人工）与预算触顶态可单步恢复
  const resumable = goal.status === 'paused' || goal.status === 'budget_limited';
  return (
    <div className="border-b border-slate-200 bg-surface px-4 py-2" data-testid="goal-card">
      <div className="flex items-center gap-2">
        <span
          data-testid="goal-status-dot"
          className={`inline-block h-2 w-2 shrink-0 rounded-full ${meta.badge}`}
          aria-hidden="true"
        />
        <span data-testid="goal-status-label" className="text-sm font-medium">
          {meta.label}
        </span>
        {budget !== null ? (
          <div className="flex flex-1 items-center gap-2" title="目标 token 预算用量">
            <div
              role="progressbar"
              aria-valuenow={percent}
              aria-valuemin={0}
              aria-valuemax={100}
              className="h-1.5 flex-1 overflow-hidden rounded-full bg-slate-200"
            >
              <div
                className={percent > 90 ? 'h-full bg-red-500' : 'h-full bg-brand-500'}
                style={{ width: `${percent}%` }}
              />
            </div>
            <span className="text-xs tabular-nums text-slate-500">
              {used.toLocaleString()} / {budget.toLocaleString()}
            </span>
          </div>
        ) : null}
        {resumable ? (
          <button
            type="button"
            disabled={props.busy}
            className="rounded-md bg-brand-500 px-3 py-1 text-xs text-white disabled:opacity-50"
            onClick={() => props.onResume?.()}
          >
            恢复执行
          </button>
        ) : null}
      </div>
      {/* pause_reason 提示条（置 paused 原因——审批触发命令/等人工语义；resume 后清空） */}
      {goal.pauseReason ? (
        <p className="mt-1 text-xs text-amber-700" role="note">
          {goal.pauseReason}
        </p>
      ) : null}
    </div>
  );
}
