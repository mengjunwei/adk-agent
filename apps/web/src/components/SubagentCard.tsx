// 子代理状态卡最小 UI（subagent P3 Task 6）：launches+adk_runs 事实源的只读投影
// 渲染。数据流：GET 回读装载（useSubagentSnapshots → subagents_loaded）+ SSE 三
// 变体实时 upsert（reducer subagent_started/waiting_approval/finished 分支）——
// 组件零内部状态（折叠态除外），快照驱动纯展示。树形聚合最小形态 = 卡片挂父会话
// 消息流 map 渲染，不建独立树视图页（计划裁定）。
import { useState } from 'react';
import { Link } from 'react-router';
import type { SubagentSnapshot } from '@/api/types';

/** 七态徽标元数据（框架 SubagentStatus::as_str() camelCase 串 → 中文文案 + 色彩
 * 区分；ts-rs status 为 string——未知值兜灰，协议前向兼容）。 */
const STATUS_META: Record<string, { label: string; badge: string }> = {
  queued: { label: '排队中', badge: 'bg-[var(--muted)]' },
  running: { label: '运行中', badge: 'bg-[var(--accent)]' },
  waitingForHuman: { label: '等待人工', badge: 'bg-[var(--doing)]' },
  parked: { label: '已停靠', badge: 'bg-[var(--warn)]' },
  completed: { label: '已完成', badge: 'bg-[var(--done)]' },
  failed: { label: '失败', badge: 'bg-[var(--error)]' },
  cancelled: { label: '已取消', badge: 'bg-[var(--muted)]' },
};

/** 结果预览折叠窗长度：超过即默认折叠（展开看全文）。 */
const PREVIEW_FOLD = 120;

export interface SubagentCardProps {
  subagent: SubagentSnapshot;
}

/** 子代理状态卡：七态徽标 + 任务摘要 + 结果预览折叠 + error 红条（纯展示）。 */
export function SubagentCard(props: SubagentCardProps) {
  const { subagent } = props;
  const [expanded, setExpanded] = useState(false);
  const meta = STATUS_META[subagent.status] ?? { label: subagent.status, badge: 'bg-[var(--muted)]' };
  // 归一 undefined→null（wire skip_serializing_if 省略 None 字段时运行时为
   // undefined——`!== null` 守卫放行导致 .length 崩，真机会话 01a250dc 实证）
  const result: string | null = subagent.resultPreview ?? null;
  const errorPreview: string | null = subagent.errorPreview ?? null;
  const foldable = result !== null && result.length > PREVIEW_FOLD;
  return (
    <div
      className="my-1.5 max-w-[88%] rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-4 py-2 transition-colors duration-150 hover:border-[var(--border-hover)]"
      data-testid="subagent-card"
    >
      <div className="flex items-center gap-2">
        <span
          data-testid="subagent-status-dot"
          className={`inline-block h-2 w-2 shrink-0 rounded-full ${meta.badge}`}
          aria-hidden="true"
        />
        <span className="text-sm font-medium">{subagent.name}</span>
        <span
          data-testid="subagent-status-label"
          className={`rounded px-1.5 py-0.5 text-xs text-white ${meta.badge}`}
        >
          {meta.label}
        </span>
        {/* mode 徽标（fork Task 4 最小消费）：fork = 父会话历史复制；fresh
         * （缺省态）不渲染——视觉零噪音。未知值同 fresh 兜底不显。 */}
        {subagent.mode === 'fork' ? (
          <span
            data-testid="subagent-mode-badge"
            className="rounded border border-violet-500 px-1.5 py-0.5 text-xs font-medium text-violet-600"
            title="fork：复制父会话历史启动"
          >
            Fork
          </span>
        ) : null}
        <span className="font-mono text-xs tabular-nums text-[var(--muted)]" title={`子会话 ${subagent.sessionId}`}>
          #{subagent.id} · {subagent.runs} 轮
        </span>
        {/* 子会话工具流入口（审计 P2）：subagent-{id} 隔离会话的消息流承载子代理
         * 的完整工具调用流（工具卡/diff 视图同款渲染）——参照 ChildAgentCard 展开体
         * 工具流的现成通道（子代理工具事件不落快照，内嵌展开体需后端联动另行排期） */}
        <Link
          to={`/sessions/${subagent.sessionId}`}
          className="ml-auto shrink-0 rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-xs text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
          data-testid="subagent-session-link"
          title={`打开子会话 ${subagent.sessionId} 查看工具调用流`}
        >
          工具流
        </Link>
      </div>
      {/* 任务摘要（首轮 task 文本，单行截断——全文走子会话消息流） */}
      <p className="mt-1 truncate text-xs text-[var(--muted-light)]" title={subagent.task}>
        {subagent.task}
      </p>
      {/* 结果预览折叠（最近一轮最终答案——服务端已 1024B clip）：长结果默认折叠 */}
      {result ? (
        foldable && !expanded ? (
          <div className="mt-1 flex items-center gap-2">
            <p className="flex-1 truncate text-xs text-[var(--muted-light)]">{result.slice(0, PREVIEW_FOLD)}</p>
            <button
              type="button"
              className="shrink-0 text-xs text-[var(--accent)]"
              onClick={() => setExpanded(true)}
            >
              展开结果
            </button>
          </div>
        ) : (
          <>
            <p className="mt-1 whitespace-pre-wrap text-xs text-[var(--muted-light)]">{result}</p>
            {foldable ? (
              <button
                type="button"
                className="mt-1 text-xs text-[var(--accent)]"
                onClick={() => setExpanded(false)}
              >
                收起
              </button>
            ) : null}
          </>
        )
      ) : null}
      {/* 失败/取消原因红条（errorPreview——1024B clip 预览） */}
      {errorPreview ? (
        <p className="mt-1 text-xs text-red-600" role="alert">
          {errorPreview}
        </p>
      ) : null}
    </div>
  );
}
