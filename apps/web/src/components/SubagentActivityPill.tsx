// 活跃聚合胶囊 + 子代理列表面板（形态重构批——对齐参照实现消息流底部聚合
// 形态）：活跃（queued/running）子代理计数胶囊（`●●● 活跃中 N`——快照派生
// 实时）挂消息流尾部子代理区；点击弹 Portal 列表面板（逐行 = 状态图标 +
// 名称 + 已运行时长 + 停止钮——逐子代理单独停止，规格 3 参照形态）。
//
// 交互：点击胶囊 toggle 面板 / Esc / 面板外点击关闭；行点击（非停止钮区）
// = 开子会话分屏（与消息流条目行同语义——规格 4「点行 → 右侧分栏」）；
// 停止钮行内二次确认（不可逆操作防误触，3s 无操作自动回退——GoalCard
// clearConfirming 先例同款）。
//
// 数据流：活跃集由宿主页（ChatPage）从 state.subagents 派生（快照唯一事实
// 源投影）；停止走 POST /subagents/{id}/cancel（宿主页装配回包 upsert——
// 空闲会话页无 SSE 通道时的唯一即时刷新路径），终态收敛仍以 SSE 推送为准。
import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { StatusGlyphIcon, subagentStatusMeta } from '@/components/SubagentCard';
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

export interface SubagentActivityPillProps {
  /** 活跃快照集（宿主页派生：queued+running——快照唯一事实源投影） */
  active: SubagentSnapshot[];
  /** 行点击回调（开子会话分屏——宿主页写 ?child= query） */
  onOpenTools?: (subagent: SubagentSnapshot) => void;
  /** 停止回调（宿主页 POST cancel——回包 upsert 由宿主承担）；缺省时停止
   * 钮不渲染（未来非会话页复用无操作面不炸） */
  onCancel?: (subagent: SubagentSnapshot) => Promise<unknown> | void;
}

/** 活跃聚合胶囊：`●●● 活跃中 N`（跳动点 + 计数）；点击弹列表面板。 */
export function SubagentActivityPill(props: SubagentActivityPillProps) {
  const { active } = props;
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const anchorRef = useRef<HTMLButtonElement | null>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  // 确认态与在途态（逐行独立——id 键）：不可逆停止操作防误触 + 防重复提交
  const [confirmingId, setConfirmingId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  // 确认态 3s 无操作自动回退（GoalCard 先例同款）
  useEffect(() => {
    if (!confirmingId) return;
    const timer = setTimeout(() => setConfirmingId(null), 3000);
    return () => clearTimeout(timer);
  }, [confirmingId]);
  // Esc / 面板外点击关闭（面板与胶囊自身点击不关——mousedown 先于 click 触发，
  // toggle 路径经胶囊 onClick 自身承担）
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node | null;
      if (panelRef.current?.contains(t) || anchorRef.current?.contains(t)) return;
      setOpen(false);
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('mousedown', onDown);
    return () => {
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('mousedown', onDown);
    };
  }, [open]);

  const toggle = () => {
    if (open) {
      setOpen(false);
      return;
    }
    const rect = anchorRef.current?.getBoundingClientRect();
    if (rect) setPos({ left: Math.max(8, rect.right - 288), top: rect.top - 8 });
    setOpen(true);
  };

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
    setConfirmingId(null);
  };

  return (
    <>
      {/* 聚合胶囊：跳动三点 + 活跃中 N（快照派生实时；aria-expanded 面板语义） */}
      <button
        type="button"
        ref={anchorRef}
        data-testid="subagent-activity-pill"
        aria-haspopup="dialog"
        aria-expanded={open}
        title="活跃子代理列表（点击展开，可逐个停止）"
        onClick={toggle}
        className="my-1 flex w-fit cursor-pointer items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:border-[var(--border-hover)] hover:text-[var(--text-h)]"
      >
        <span className="flex items-center gap-0.5" aria-hidden="true">
          {[0, 1, 2].map((i) => (
            <span
              key={i}
              className="inline-block h-1.5 w-1.5 rounded-full bg-[var(--accent)] motion-safe:animate-pulse"
              style={{ animationDelay: `${i * 200}ms` }}
            />
          ))}
        </span>
        <span data-testid="subagent-activity-count">活跃中 {active.length}</span>
      </button>
      {open && pos
        ? createPortal(
            <div
              ref={panelRef}
              data-testid="subagent-activity-panel"
              role="dialog"
              aria-label="活跃子代理列表"
              className="fixed z-50"
              style={{ left: pos.left, top: pos.top, transform: 'translateY(-100%)' }}
            >
              {/* 列表面板（参照规格 3：rounded 容器 + 逐行条目；②③类串修正——
                  图标 size 语义 + 名称 truncate + 时长 text-xs subtle + 右侧操作） */}
              <div className="flex max-h-[50vh] w-72 flex-col overflow-auto rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] p-1.5 shadow-[var(--shadow-md,0_4px_12px_rgba(0,0,0,0.15))]">
                {active.map((snap) => {
                  const meta = subagentStatusMeta(snap.status);
                  return (
                    <div
                      key={snap.id}
                      data-testid="subagent-activity-row"
                      className="flex items-center gap-2 rounded-[var(--radius-sm)] px-1.5 py-1.5"
                    >
                      {/* 行主体（点击开分屏——与消息流条目行同语义） */}
                      <div
                        role="button"
                        tabIndex={0}
                        title={`分屏查看子会话 ${snap.sessionId}`}
                        data-testid="subagent-activity-row-open"
                        onClick={() => props.onOpenTools?.(snap)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            props.onOpenTools?.(snap);
                          }
                        }}
                        className="flex min-w-0 flex-1 cursor-pointer select-none items-center gap-2"
                      >
                        <StatusGlyphIcon glyph={meta.glyph} badge={meta.badge} />
                        <span
                          className="min-w-0 flex-1 truncate text-sm font-normal text-[var(--text)]"
                          title={snap.task}
                        >
                          {snap.name}
                        </span>
                        <span
                          data-testid="subagent-activity-elapsed"
                          className="shrink-0 whitespace-nowrap text-xs tabular-nums text-[var(--muted)]"
                        >
                          <Elapsed prefix="已运行" since={snap.createdAt} />
                        </span>
                      </div>
                      {/* 停止位：⛔ 钮 → 行内二次确认（确认停止？[停止][取消]）；
                          onCancel 缺省不渲染（无操作面场景） */}
                      {props.onCancel ? (
                        confirmingId === snap.id ? (
                          <span
                            className="flex shrink-0 items-center gap-1"
                            data-testid="subagent-stop-confirm"
                          >
                            <span className="text-xs text-[var(--error)]">停止？</span>
                            <button
                              type="button"
                              disabled={busyId === snap.id}
                              data-testid="subagent-stop-confirm-yes"
                              onClick={() => stop(snap)}
                              className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--error)] px-1.5 py-0.5 text-xs font-medium text-[var(--error)] disabled:opacity-50"
                            >
                              {busyId === snap.id ? '停止中…' : '停止'}
                            </button>
                            <button
                              type="button"
                              data-testid="subagent-stop-confirm-no"
                              onClick={() => setConfirmingId(null)}
                              className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-1.5 py-0.5 text-xs text-[var(--muted)]"
                            >
                              取消
                            </button>
                          </span>
                        ) : (
                          <button
                            type="button"
                            aria-label={`停止子代理 ${snap.name}`}
                            title="停止该子代理"
                            data-testid="subagent-stop-btn"
                            disabled={busyId === snap.id}
                            onClick={() => setConfirmingId(snap.id)}
                            className="flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-full text-[var(--muted)] transition-colors hover:bg-[var(--error)]/10 hover:text-[var(--error)] disabled:cursor-not-allowed disabled:opacity-50"
                          >
                            <svg
                              width="13"
                              height="13"
                              viewBox="0 0 24 24"
                              fill="none"
                              stroke="currentColor"
                              strokeWidth={2.5}
                              strokeLinecap="round"
                              strokeLinejoin="round"
                              aria-hidden="true"
                            >
                              <circle cx="12" cy="12" r="10" />
                              <path d="m15 9-6 6" />
                              <path d="m9 9 6 6" />
                            </svg>
                          </button>
                        )
                      ) : null}
                    </div>
                  );
                })}
                {active.length === 0 ? (
                  <div className="px-2 py-1.5 text-xs text-[var(--muted)]" data-testid="subagent-activity-empty">
                    无活跃子代理
                  </div>
                ) : null}
              </div>
            </div>,
            document.body,
          )
        : null}
    </>
  );
}

/** 行内时长（独立小组件吃 hook——列表行逐行 1s tick）。 */
function Elapsed(props: { prefix: string; since: string }) {
  const text = useElapsedText(props.since);
  return (
    <>
      {props.prefix} {text}
    </>
  );
}
