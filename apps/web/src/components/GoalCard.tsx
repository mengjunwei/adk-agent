// goal 胶囊 + 详情面板（用户裁定：goal 状态条对齐参照实现——底部全宽通栏
// 撤除，composer 工具行胶囊化）。数据流不变：goals 表唯一事实源的投影渲染，
// GET 回读装载（useGoalSnapshot）+ SSE GoalUpdated 实时刷新（reducer
// goal_updated 分支整体替换快照）。
//
// 形态（对齐参照 GoalBar 胶囊 + UsageIndicator 面板先例）：
// - 胶囊主视图（composer 工具行，容量圆环左邻）：状态点（五态色）+ 目标
//   摘要单行截断——无按钮无计量（信息密度收进面板，主视图只留在场感）；
// - 详情面板：Portal 到 body + fixed 按胶囊 rect 实测定位（composer 嵌套
//   容器 CSS absolute 基准失控——真机乱飘实证，等价方案与 UsageIndicator
//   同源）；目标全文 + 活跃时长 + 预算进度 + 单态主操作钮（active→暂停 /
//   resumable→恢复执行——只显当前态对应的那一个，绝不三钮平铺）+ 次要行
//   （标记完成行内确认）+ danger 位（清除行内确认）。
// - 显隐交互：悬停显/延迟 150ms 隐（面板内悬停保持——UsageIndicator 同款）；
//   点击钉住（触屏/键盘路径——钉住态不受移开影响，Esc 或再点关闭）。
import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { GoalSnapshot } from '@/api/types';

/** 五态徽标元数据（中文文案 + 色彩区分；ts-rs status 为 string——未知值兜灰）。
 * 对齐参照五态色形：active 运行蓝 / paused 已暂停 / complete 完成绿；本仓库
 * 后端无 verifying/failed 态——blocked 红系承载 failed 位、budget_limited
 * 黄系警示（同形态语义的本地枚举映射）。 */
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

/** 时长 title 口径（Q4 对齐）：存量行无计量数据回落 createdAt 起算近似时，
 * title 与实际口径一致——不再谎称"暂停/阻塞期不计入"（近似值含全时段）。 */
function elapsedTitle(goal: GoalSnapshot): string {
  const approx = Number(goal.timeUsedSeconds ?? 0) <= 0;
  return approx
    ? '目标时长（近似——存量行无精确计量，自创建起算含暂停期）'
    : '目标活跃时长（执行中累计——暂停/阻塞期不计入）';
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

/** goal 胶囊（原底部通栏 GoalCard 的胶囊化形态）：主视图 = 状态点 + 目标摘要；
 * 悬停/点击显 Portal 详情面板（目标全文/活跃时长/预算进度/单态操作钮 +
 * 标记完成次钮 + 清除 danger 位——四操作经面板可达）。 */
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
  // 单态主钮口径：active→暂停；paused/budget_limited→恢复执行（waitingAsk
  // 恢复路径走回答而非按钮）；blocked 人工介入（恢复通道是审批/回答非单步
  // resume）、complete 终态——均无主钮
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

  // ── 面板显隐（UsageIndicator 同款 Portal 模式）──
  const [open, setOpen] = useState(false);
  // 点击钉住态：不受 hover 离开影响（触屏/键盘路径）；再点胶囊或 Esc 解除
  const [pinned, setPinned] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const anchorRef = useRef<HTMLButtonElement | null>(null);
  const closeTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(closeTimer.current), []);
  const show = () => {
    window.clearTimeout(closeTimer.current);
    const rect = anchorRef.current?.getBoundingClientRect();
    if (rect) setPos({ left: Math.max(8, rect.right - 288), top: rect.top - 8 });
    setOpen(true);
  };
  const hideDelayed = () => {
    if (pinned) return; // 钉住态 hover 离开不隐（唯一关闭路径：再点/Esc）
    window.clearTimeout(closeTimer.current);
    closeTimer.current = window.setTimeout(() => setOpen(false), 150);
  };
  // Esc 关闭（钉住态主路径；setter 稳定引用 + ref——effect deps 干净）
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        window.clearTimeout(closeTimer.current);
        setPinned(false);
        setOpen(false);
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open]);

  return (
    <>
      {/* 胶囊主视图：状态点 + 目标摘要（单行截断 + title 悬浮全文）；
          点击钉住面板（再点解除），悬停即显（UsageIndicator 同款） */}
      <button
        type="button"
        ref={anchorRef}
        data-testid="goal-capsule"
        aria-haspopup="dialog"
        aria-expanded={open}
        title={goal.objective}
        className="flex min-w-0 max-w-56 cursor-pointer items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 transition-colors hover:border-[var(--border-hover)]"
        onMouseEnter={show}
        onMouseLeave={hideDelayed}
        onClick={() => {
          if (pinned) {
            window.clearTimeout(closeTimer.current);
            setPinned(false);
            setOpen(false);
          } else {
            setPinned(true);
            show();
          }
        }}
      >
        <span
          data-testid="goal-status-dot"
          className={`inline-block h-2 w-2 shrink-0 rounded-full ${meta.badge}`}
          aria-hidden="true"
        />
        <span
          data-testid="goal-capsule-summary"
          className="min-w-0 truncate text-xs text-[var(--text-h)]"
        >
          {goal.objective}
        </span>
      </button>
      {open && pos
        ? createPortal(
            <div
              data-testid="goal-panel"
              role="dialog"
              aria-label="目标详情"
              className="fixed z-50"
              style={{ left: pos.left, top: pos.top, transform: 'translateY(-100%)' }}
              onMouseEnter={() => window.clearTimeout(closeTimer.current)}
              onMouseLeave={hideDelayed}
            >
              {/* 高度钳制（评审 M-5 顺手修）：超长 objective 向上弹出可溢出视口
                  顶部——max-h 60vh + 纵向滚动兜底 */}
              <div className="flex max-h-[60vh] w-72 flex-col gap-2 overflow-auto rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] p-3 shadow-[var(--shadow-md,0_4px_12px_rgba(0,0,0,0.15))]">
                {/* 状态行：徽标 + 标签 + 活跃时长（面板承载计量——主视图零密度） */}
                <div className="flex items-center gap-2">
                  <span
                    className={`inline-block h-2 w-2 shrink-0 rounded-full ${meta.badge}`}
                    aria-hidden="true"
                  />
                  <span data-testid="goal-status-label" className="shrink-0 text-sm font-medium">
                    {meta.label}
                  </span>
                  <span
                    data-testid="goal-elapsed"
                    className="ml-auto shrink-0 font-mono text-xs tabular-nums text-[var(--muted)]"
                    title={elapsedTitle(goal)}
                  >
                    {elapsed}
                  </span>
                </div>
                {/* 目标全文（面板内不截断 wrap 呈现） */}
                <p
                  data-testid="goal-objective"
                  className="break-words text-sm leading-relaxed text-[var(--text-h)]"
                >
                  {goal.objective}
                </p>
                {/* 预算进度（无预算隐藏——通栏时代同口径收进面板） */}
                {budget !== null ? (
                  <div className="flex items-center gap-2" title="目标 token 预算用量">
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
                {/* pause_reason 提示条（置 paused 原因——审批触发命令/等人工语义；resume 后清空） */}
                {goal.pauseReason ? (
                  <p className="text-xs text-[var(--doing)]" role="note">
                    {goal.pauseReason}
                  </p>
                ) : null}
                {/* 操作区分隔（主钮/次钮/danger 分区呈现——非通栏三钮平铺形态） */}
                <div className="flex flex-col gap-1.5 border-t border-[var(--border)] pt-2">
                  {/* 主钮行：单态操作钮（active→暂停 / resumable→恢复执行）——
                      只显当前态对应的那个钮 */}
                  {goal.status === 'active' ? (
                    <div className="flex justify-end">
                      <button
                        type="button"
                        disabled={props.busy}
                        className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1 text-xs font-medium text-[var(--muted)] transition-colors hover:border-[var(--doing)] hover:text-[var(--doing)] disabled:opacity-50"
                        onClick={() => props.onPatch?.('paused')}
                      >
                        暂停
                      </button>
                    </div>
                  ) : resumable && !waitingAsk ? (
                    <div className="flex justify-end">
                      <button
                        type="button"
                        disabled={props.busy}
                        className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(2,99,159,0.8)] [background-image:linear-gradient(180deg,#0a8fd0_0%,#02639f_100%)] px-3 py-1 text-xs font-medium text-white disabled:opacity-50"
                        onClick={() => props.onResume?.()}
                      >
                        恢复执行
                      </button>
                    </div>
                  ) : null}
                  {/* 次要行：标记完成（行内二次确认）+ 清除（danger 位行内二次
                      确认）；确认态互斥（进入一方即退出另一方）。complete 终态：
                      左位终态在场文案，清除保持可达（换目标通道） */}
                  {clearConfirming ? (
                    <div className="flex items-center justify-end gap-1.5" data-testid="goal-clear-confirm">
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
                  ) : confirming ? (
                    <div className="flex items-center justify-end gap-1.5">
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
                    </div>
                  ) : (
                    <div className="flex items-center justify-between gap-2">
                      {!terminal ? (
                        <button
                          type="button"
                          disabled={props.busy}
                          className="cursor-pointer rounded-[var(--radius-sm)] px-1 py-0.5 text-xs text-[var(--muted)] transition-colors hover:text-[var(--done)] disabled:opacity-50"
                          onClick={() => {
                            setClearConfirming(false);
                            setConfirming(true);
                          }}
                        >
                          标记完成
                        </button>
                      ) : (
                        <span className="text-xs text-[var(--muted)]">目标已完成</span>
                      )}
                      {/* danger 位：清除（显式销毁——恒显含 complete 终态） */}
                      <button
                        type="button"
                        disabled={props.busy}
                        data-testid="goal-clear"
                        className="cursor-pointer rounded-[var(--radius-sm)] px-1 py-0.5 text-xs text-[var(--muted)] transition-colors hover:text-[var(--error)] disabled:opacity-50"
                        onClick={() => {
                          setConfirming(false);
                          setClearConfirming(true);
                        }}
                      >
                        清除目标
                      </button>
                    </div>
                  )}
                </div>
              </div>
            </div>,
            document.body,
          )
        : null}
    </>
  );
}
