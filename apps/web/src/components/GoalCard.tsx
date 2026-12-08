// goal 状态卡（Task 10 最小 UI + 审计 P2 补全）：goals 表唯一事实源的投影渲染。
// 数据流：GET 回读装载（useGoalSnapshot）+ SSE GoalUpdated 实时刷新（reducer
// goal_updated 分支整体替换快照）。审计 P2 对齐参照 GoalBar：objective 全文行
// （截断 + title 悬浮）、已用时长（createdAt 起算）、操作钮组（暂停/标记完成，
// 恢复钮既有；清除需后端 DELETE 端点——登记另行排期）。
import { useEffect, useState } from 'react';
import type { GoalSnapshot } from '@/api/types';

/** 五态徽标元数据（中文文案 + 色彩区分；ts-rs status 为 string——未知值兜灰）。 */
const STATUS_META: Record<string, { label: string; badge: string }> = {
  active: { label: '进行中', badge: 'bg-[var(--accent)]' },
  paused: { label: '已暂停', badge: 'bg-[var(--doing)]' },
  blocked: { label: '已阻塞', badge: 'bg-[var(--error)]' },
  budget_limited: { label: '预算耗尽', badge: 'bg-[var(--warn)]' },
  complete: { label: '已完成', badge: 'bg-[var(--done)]' },
};

/** 秒 → 紧凑时长（s<60 → "Xs"；<60m → "Xm Ys"；否则 "Xh Ym"——参照 GoalBar 同款）。 */
function formatDuration(sec: number): string {
  const s = Math.max(0, Math.floor(sec));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/**
 * goal 已用秒数（后端联动批 2 精确计量）：timeUsedSeconds = 服务端活跃段累计
 * （结账段 + 在途段）——active 态在快照时点后继续增长，本地补算 now - updatedAt
 * 的增量；非 active 态时长冻结直接用。timeUsedSeconds 为 0（存量行无计量数据）
 * 回落 createdAt 起算近似（暂停期一并计入的旧口径——旧会话不倒退）。
 */
function goalElapsedSeconds(goal: GoalSnapshot): number {
  const measured = Number(goal.timeUsedSeconds ?? 0);
  if (measured <= 0) {
    return (Date.now() - Date.parse(goal.createdAt)) / 1000;
  }
  if (goal.status !== 'active') return measured;
  // active 在途段：快照 updated_at 后的增量本地补算（30s tick 刷新）
  const since = Date.parse(goal.updatedAt);
  const drift = Number.isFinite(since) ? Math.max(0, (Date.now() - since) / 1000) : 0;
  return measured + drift;
}

export interface GoalCardProps {
  goal: GoalSnapshot;
  /** 恢复请求在途（PATCH 未返回期间按钮禁用防重复点击）。 */
  busy: boolean;
  /** 恢复回调（PATCH status=active——服务端 resume_goal 续跑；快照刷新走 SSE 推送）。 */
  onResume?(): void;
  /** 状态变更回调（暂停/标记完成共用 PATCH 通道；ChatPage 装配，快照刷新
   * 同样走 SSE 推送不本地回写——onResume 防双写原则同源）。 */
  onPatch?(status: string): void;
  /** 清除回调（后端联动批 3：DELETE /api/sessions/{id}/goal——行删除 + 在途轮
   * 取消；回包后 ChatPage 本地归零卡面）。 */
  onClear?(): void;
  /** ask 挂起判定（追加批 C）：goal paused 且本会话有 ask_user 等待表挂起——
   * 呈"等待回答"语义（与审批卡"等待你的回答"一致；"已暂停+恢复执行"的矛盾
   * 消除），恢复钮不出现（回答/审批决定后的 resume 才是恢复路径）。 */
  waitingAsk?: boolean;
}

/** goal 状态卡：五态徽标 + 目标全文 + 已用时长 + 预算进度（无预算隐藏）+
 * pause_reason 提示条 + 操作钮组（暂停/标记完成/恢复——恢复仅 paused/budget_limited
 * 可见；标记完成行内二次确认，complete 冻结不可逆）。 */
export function GoalCard(props: GoalCardProps) {
  const { goal } = props;
  // ask 挂起态（追加批 C）：paused + ask_user 等待 → 徽标覆盖为"等待回答"
  //（蓝系 accent-secondary——ask 卡面同族语义色），恢复钮隐藏
  const waitingAsk = props.waitingAsk === true && goal.status === 'paused';
  const meta = waitingAsk
    ? { label: '等待回答', badge: 'bg-[var(--accent-secondary)]' }
    : (STATUS_META[goal.status] ?? { label: goal.status, badge: 'bg-[var(--muted)]' });
  // bigint（ts-rs 对 i64 的映射）归一 number：运行时 JSON.parse 实为 number，
  // Number() 兜底 bigint 场景（与 reducer 的 context_usage 归一惯例一致）
  const used = Number(goal.tokensUsed);
  const budget = goal.tokenBudget === null ? null : Number(goal.tokenBudget);
  const percent =
    budget !== null && budget > 0 ? Math.min(100, Math.round((used / budget) * 100)) : 0;
  // 恢复入口语义：仅暂停态（审批等人工）与预算触顶态可单步恢复
  const resumable = goal.status === 'paused' || goal.status === 'budget_limited';
  const terminal = goal.status === 'complete';
  // 已用时长（后端联动批 2 精确计量）：goal.timeUsedSeconds 是服务端活跃段结账
  // 累计（active_seconds + 在途段）——active 态在途段继续增长，本地 tick 按
  // SSE/GET 快照时点递增显示；>0 缺失（存量行无计量数据）回落 createdAt 起算
  // 近似（旧会话不倒退）。30s tick 刷新显示
  const [elapsed, setElapsed] = useState(() =>
    formatDuration(goalElapsedSeconds(goal)),
  );
  useEffect(() => {
    const tick = () => setElapsed(formatDuration(goalElapsedSeconds(goal)));
    tick();
    const timer = setInterval(tick, 30_000);
    return () => clearInterval(timer);
  }, [goal]);
  // 标记完成行内确认态（complete 冻结不可逆——二次确认防误触；3s 无操作自动回退）
  const [confirming, setConfirming] = useState(false);
  useEffect(() => {
    if (!confirming) return;
    const timer = setTimeout(() => setConfirming(false), 3000);
    return () => clearTimeout(timer);
  }, [confirming]);
  // 清除行内确认态（后端联动批 3：清除是显式销毁——goal 行删除 + 在途轮取消
  // 不可逆，danger 语言 + 二次确认防误触；与完成确认互斥——进入清除确认即退出
  // 完成确认。3s 无操作自动回退同款）
  const [clearConfirming, setClearConfirming] = useState(false);
  useEffect(() => {
    if (!clearConfirming) return;
    const timer = setTimeout(() => setClearConfirming(false), 3000);
    return () => clearTimeout(timer);
  }, [clearConfirming]);
  return (
    <div className="border-b border-[var(--border)] bg-[var(--card)] px-4 py-2" data-testid="goal-card">
      <div className="flex items-center gap-2">
        <span
          data-testid="goal-status-dot"
          className={`inline-block h-2 w-2 shrink-0 rounded-full ${meta.badge}`}
          aria-hidden="true"
        />
        <span data-testid="goal-status-label" className="shrink-0 text-sm font-medium">
          {meta.label}
        </span>
        {/* 目标全文（flex-1 弹性截断 + title 悬浮——参照 goal-objective 同形态） */}
        <span
          data-testid="goal-objective"
          className="min-w-0 flex-1 truncate text-sm text-[var(--text-h)]"
          title={goal.objective}
        >
          {goal.objective}
        </span>
        <span
          data-testid="goal-elapsed"
          className="shrink-0 font-mono text-xs tabular-nums text-[var(--muted)]"
          title="目标活跃时长（执行中累计——暂停/阻塞期不计入）"
        >
          {elapsed}
        </span>
        {budget !== null ? (
          <div className="flex w-40 shrink-0 items-center gap-2" title="目标 token 预算用量">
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
              {used.toLocaleString()} / {budget.toLocaleString()}
            </span>
          </div>
        ) : null}
        {/* 操作钮组（参照 goal-actions）：非终态可用——暂停（active）/标记完成
            （行内确认）；恢复（resumable 态）沿既有主钮；清除恒显（含 complete
            终态——新目标覆盖之外的换目标通道）danger 行内确认 */}
        {clearConfirming ? (
          <div className="flex shrink-0 items-center gap-1.5" data-testid="goal-clear-confirm">
            <span className="text-xs text-[var(--error)]">清除目标及在途轮？</span>
            <button
              type="button"
              disabled={props.busy}
              data-testid="goal-confirm-clear"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--error)] px-2.5 py-1 text-xs font-medium text-[var(--error)] disabled:opacity-50"
              onClick={() => {
                setClearConfirming(false);
                props.onClear?.();
              }}
            >
              确认清除
            </button>
            <button
              type="button"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)]"
              onClick={() => setClearConfirming(false)}
            >
              取消
            </button>
          </div>
        ) : !terminal ? (
          <div className="flex shrink-0 items-center gap-1.5">
            {confirming ? (
              <>
                <button
                  type="button"
                  disabled={props.busy}
                  data-testid="goal-confirm-complete"
                  className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--done)] px-2.5 py-1 text-xs font-medium text-[var(--done)] disabled:opacity-50"
                  onClick={() => {
                    setConfirming(false);
                    props.onPatch?.('complete');
                  }}
                >
                  确认完成
                </button>
                <button
                  type="button"
                  className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)]"
                  onClick={() => setConfirming(false)}
                >
                  取消
                </button>
              </>
            ) : (
              <>
                {goal.status === 'active' ? (
                  <button
                    type="button"
                    disabled={props.busy}
                    className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:border-[var(--doing)] hover:text-[var(--doing)] disabled:opacity-50"
                    onClick={() => props.onPatch?.('paused')}
                  >
                    暂停
                  </button>
                ) : null}
                <button
                  type="button"
                  disabled={props.busy}
                  className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:border-[var(--done)] hover:text-[var(--done)] disabled:opacity-50"
                  onClick={() => setConfirming(true)}
                >
                  标记完成
                </button>
                <button
                  type="button"
                  disabled={props.busy}
                  data-testid="goal-clear"
                  className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:border-[var(--error)] hover:text-[var(--error)] disabled:opacity-50"
                  onClick={() => setClearConfirming(true)}
                >
                  清除
                </button>
              </>
            )}
          </div>
        ) : (
          // complete 终态：常规操作钮组隐藏（CASE ① 冻结），清除保持可达——
          // 新目标覆盖之外的显式换目标通道（参照 goal-actions 无终态限制同口径）
          <button
            type="button"
            disabled={props.busy}
            data-testid="goal-clear"
            className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:border-[var(--error)] hover:text-[var(--error)] disabled:opacity-50"
            onClick={() => setClearConfirming(true)}
          >
            清除
          </button>
        )}
        {resumable && !waitingAsk ? (
          <button
            type="button"
            disabled={props.busy}
            className="shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(2,99,159,0.8)] [background-image:linear-gradient(180deg,#0a8fd0_0%,#02639f_100%)] px-3 py-1 text-xs font-medium text-white disabled:opacity-50"
            onClick={() => props.onResume?.()}
          >
            恢复执行
          </button>
        ) : null}
      </div>
      {/* pause_reason 提示条（置 paused 原因——审批触发命令/等人工语义；resume 后清空） */}
      {goal.pauseReason ? (
        <p className="mt-1 text-xs text-[var(--doing)]" role="note">
          {goal.pauseReason}
        </p>
      ) : null}
    </div>
  );
}
