// activity 胶囊（胶囊组重构批——对齐参照实现 activity 胶囊逆向规格）：快照
// 全量派生统计文案（活跃中 N / 已结束 N · 失败 P）+ Popover 行列表（逐子代理
// 行 = 状态图标 + 名称 + 状态文案/停止钮）。挂 composer 上沿与 goal 胶囊并排
// （StatusCapsuleGroup 互斥单开——开一枚关其它）。
//
// 统计口径（subagentCapsuleStats 纯函数；item 337 B1 修正）：
// - active = queued+running+waitingForHuman+parked —— 停靠审批/停靠待命也是
//   在途生命周期（修正前双不算 → 子任务停靠审批时胶囊反显「活跃中 0」），
//   active>0 → 主文案 `活跃中 {N}`；
// - 无活跃但有终态（completed+failed+cancelled）→ `已结束 {N}`；
// - failed>0 → 次级段追加 `· 失败 {P}`（主次同 span 前置空格——参照 activity
//   计数形态）。
//
// 行列表（参照 Popover 行列表规格）：全宽行按钮（flex w-full items-center gap-2
// rounded-lg px-2 py-2 hover 底），行内状态图标 + 名称；running 行右侧停止钮
// （ghost h-6 图标+文案，stopPropagation——行点击是开分屏语义），waitingForHuman
// 行右侧「去处理」钮（B2 轻量审批透传——打开子会话分屏定位审批卡，stopPropagation
// 同款口径），其余行右侧状态文案；行点击 = 开子会话分屏（宿主页写 ?child= query）。
//
// 数据流：快照表由宿主页（ChatPage）投影（GET 回读 + SSE 四变体实时 upsert）；
// 停止走 POST /subagents/{id}/cancel（宿主页装配回包 upsert——空闲会话页无 SSE
// 通道时的唯一即时刷新路径），终态收敛仍以 SSE 推送为准。
import { useEffect, useState } from 'react';
import { StatusCapsule } from '@/components/StatusCapsule';
import { StatusGlyphIcon, subagentStatusMeta } from '@/components/subagentStatus';
import { formatWorkDuration } from '@/utils/chatFlow';
import type { SubagentSnapshot } from '@/api/types';

/**
 * 起始时刻至今的已运行时长文案（1s tick 实时——「已运行 N 分 N 秒」参照形态；
 * formatWorkDuration 时/分/秒中文单位复用）。RFC3339 解析失败兜 "1 秒内"。
 * tick 走计数器 state（interval 异步回调 setState——渲染期现算 sinceIso 文案，
 * 起点变化即时生效零 effect 同步 setState）。
 * 导出供 SubagentSessionPanel 底部状态条单源复用（双源漂移禁绝）。
 */
export function useElapsedText(sinceIso: string | null | undefined, tickMs = 1000): string {
  const [, setTick] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => setTick((t) => (t + 1) % Number.MAX_SAFE_INTEGER), tickMs);
    return () => clearInterval(timer);
  }, [tickMs]);
  return elapsedOf(sinceIso);
}

function elapsedOf(sinceIso: string | null | undefined): string {
  const ms = sinceIso ? Date.parse(sinceIso) : NaN;
  if (!Number.isFinite(ms)) return '1 秒内';
  return formatWorkDuration(Date.now() - ms);
}

/** activity 胶囊统计派生（纯函数——聚合单测锁定口径；item 337 B1）：
 * active=queued+running+waitingForHuman+parked（停靠审批/停靠待命也是在途——
 * 修正前双不算，子任务停靠审批时胶囊反显「活跃中 0」）；ended=终态全集
 * （completed+failed+cancelled）；failed 单列（次级段强调位）。 */
export function subagentCapsuleStats(subagents: SubagentSnapshot[]): {
  active: number;
  ended: number;
  failed: number;
} {
  let active = 0;
  let ended = 0;
  let failed = 0;
  for (const s of subagents) {
    if (
      s.status === 'queued' ||
      s.status === 'running' ||
      s.status === 'waitingForHuman' ||
      s.status === 'parked'
    ) {
      active += 1;
    } else if (s.status === 'completed' || s.status === 'failed' || s.status === 'cancelled') {
      ended += 1;
      if (s.status === 'failed') failed += 1;
    }
  }
  return { active, ended, failed };
}

/** activity 胶囊文案组装（参照统计文案规格）：active>0 → `活跃中 {N}`；
 * 否则 ended>0 → `已结束 {N}`；空集 → null（宿主不挂胶囊）。 */
export function activityCapsuleLabel(stats: { active: number; ended: number }): string | null {
  if (stats.active > 0) return `活跃中 ${stats.active}`;
  if (stats.ended > 0) return `已结束 ${stats.ended}`;
  return null;
}

/** 活动图标（参照 MonitorActivity 图标实证：监视器框 + 心电波形——activity
 * 胶囊标识位）。 */
function ActivityIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-testid="subagent-activity-icon"
    >
      <rect x="2" y="3" width="20" height="14" rx="2" />
      <path d="M8 21h8M12 17v4M5 10h3l2-4 3 8 2-4h4" />
    </svg>
  );
}

export interface SubagentActivityPillProps {
  /** 快照全集（宿主页派生投影——GET 回读 + SSE 四变体 upsert 的快照表值集） */
  subagents: SubagentSnapshot[];
  /** 通知行统计兜底（快照域未装配/空时从落库通知行聚合——历史会话回放场景；
   * 只贡献 ended/failed 计数，行列表仍以快照为准） */
  noticeStats?: { ended: number; failed: number } | null;
  /** 行点击回调（开子会话分屏——宿主页写 ?child= query） */
  onOpenTools?: (subagent: SubagentSnapshot) => void;
  /** 停止回调（宿主页 POST cancel——回包 upsert 由宿主承担）；缺省时停止
   * 钮不渲染（未来非会话页复用无操作面不炸） */
  onCancel?: (subagent: SubagentSnapshot) => Promise<unknown> | void;
}

/** activity 胶囊：统计文案 + Popover 行列表（活跃在前，逐行图标+名称+
 * 状态文案/停止钮）。 */
export function SubagentActivityPill(props: SubagentActivityPillProps) {
  const { subagents, noticeStats } = props;
  // 快照统计 + 通知兜底合并（快照空且通知有终态时用通知计数——历史回放场景）
  const stats = subagentCapsuleStats(subagents);
  const merged =
    stats.active === 0 && stats.ended === 0 && noticeStats
      ? { active: 0, ended: noticeStats.ended, failed: noticeStats.failed }
      : stats;
  const label = activityCapsuleLabel(merged) ?? '活跃中 0';
  // 在途停止 id（防重复提交——POST 未回包期间钮禁用）
  const [busyId, setBusyId] = useState<string | null>(null);
  const stop = (snap: SubagentSnapshot) => {
    if (busyId) return;
    setBusyId(snap.id);
    try {
      const r = props.onCancel?.(snap);
      if (r && typeof (r as Promise<unknown>).finally === 'function') {
        (r as Promise<unknown>).finally(() => setBusyId(null));
      } else {
        setBusyId(null);
      }
    } catch {
      setBusyId(null);
    }
  };
  // 行序：活跃（queued/running/waitingForHuman/parked——与统计口径同集）在前，
  // 同组按登记序（created_at 升序——host.list 语义同口径）
  const isActiveStatus = (status: string): boolean =>
    status === 'queued' ||
    status === 'running' ||
    status === 'waitingForHuman' ||
    status === 'parked';
  const sorted = [...subagents].sort((a, b) => {
    const aActive = isActiveStatus(a.status) ? 0 : 1;
    const bActive = isActiveStatus(b.status) ? 0 : 1;
    if (aActive !== bActive) return aActive - bActive;
    return Date.parse(a.createdAt) - Date.parse(b.createdAt);
  });
  return (
    <StatusCapsule
      id="activity"
      icon={<ActivityIcon />}
      label={label}
      secondary={merged.failed > 0 ? `· 失败 ${merged.failed}` : undefined}
      testId="subagent-activity-pill"
      labelTestId="subagent-activity-count"
      panelTestId="subagent-activity-panel"
      ariaLabel="子代理活动列表（点击展开）"
    >
      {/* 行列表（参照 Popover 行列表规格：全宽行按钮 hover 底；running 行停止钮
          stopPropagation——行点击是开分屏语义） */}
      {sorted.map((snap) => {
        const meta = subagentStatusMeta(snap.status);
        const running = snap.status === 'running' || snap.status === 'queued';
        // B2 轻量审批透传：waitingForHuman 行「去处理」入口——打开该子会话分屏
        // 定位审批卡（行点击同语义；显式钮是停靠审批的可操作 affordance——
        // 修正前 waiting 行只有状态文案，审批停靠用户零感知零入口）
        const waiting = snap.status === 'waitingForHuman';
        return (
          <button
            key={snap.id}
            type="button"
            data-testid="subagent-activity-row"
            title={`分屏查看子会话 ${snap.sessionId}`}
            onClick={() => props.onOpenTools?.(snap)}
            className="flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-2 text-left transition-colors hover:bg-[var(--muted)]"
          >
            <StatusGlyphIcon glyph={meta.glyph} badge={meta.badge} />
            <span
              className="min-w-0 flex-1 truncate text-sm font-normal text-[var(--text)]"
              title={snap.task}
            >
              {snap.name}
            </span>
            {/* 状态位：running 行 = 停止钮（ghost h-6 图标+文案）；waitingForHuman
                行 = 「去处理」钮（B2，stopPropagation 同款口径）；其余 = 状态文案
                （七态中文——subagentStatusMeta 单源） */}
            {running && props.onCancel ? (
              <span
                role="button"
                tabIndex={0}
                data-testid="subagent-stop-btn"
                aria-label={`停止子代理 ${snap.name}`}
                title="停止该子代理"
                onClick={(e) => {
                  e.stopPropagation();
                  stop(snap);
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    e.stopPropagation();
                    stop(snap);
                  }
                }}
                className={`flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 text-xs text-[var(--muted)] transition-colors hover:text-[var(--error)] ${busyId === snap.id ? 'pointer-events-none opacity-50' : ''}`}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 24 24"
                  fill="currentColor"
                  aria-hidden="true"
                >
                  <rect x="6" y="6" width="12" height="12" rx="1.5" />
                </svg>
                {busyId === snap.id ? '停止中…' : '停止'}
              </span>
            ) : waiting && props.onOpenTools ? (
              <span
                role="button"
                tabIndex={0}
                data-testid="subagent-goto-btn"
                aria-label={`去处理子代理 ${snap.name} 的审批`}
                title="子任务等待人工处理——点击打开分屏处理审批"
                onClick={(e) => {
                  e.stopPropagation();
                  props.onOpenTools?.(snap);
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    e.stopPropagation();
                    props.onOpenTools?.(snap);
                  }
                }}
                className="flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 text-xs text-[var(--doing)] transition-colors hover:text-[var(--text-h)]"
              >
                去处理
              </span>
            ) : (
              <span
                data-testid="subagent-row-status"
                className="shrink-0 whitespace-nowrap text-xs tabular-nums text-[var(--muted)]"
              >
                {meta.label}
              </span>
            )}
          </button>
        );
      })}
      {sorted.length === 0 ? (
        <div
          className="px-2 py-1.5 text-xs text-[var(--muted)]"
          data-testid="subagent-activity-empty"
        >
          无子代理记录
        </div>
      ) : null}
    </StatusCapsule>
  );
}
