// 子代理状态卡（subagent P3 Task 6 + 后端联动批 5 三字段 + 追加批 D 紧凑化）：
// launches+adk_runs 事实源的只读投影渲染。数据流：GET 回读装载（useSubagentSnapshots
// → subagents_loaded）+ SSE 三变体实时 upsert（reducer subagent_* 分支）——组件
// 零内部状态（折叠态除外），快照驱动纯展示。
// 追加批 D 头部行对齐参照 ChildAgentCard：状态点 + 名称 + 七态徽标 + 「· N 工具 /
// 当前: xxx」（批 5 快照三字段数据源）+ 右侧 diffStats「N 个文件 +x −y」（灰/绿/
// 红数字等宽）——任务摘要行与结果折叠窗保持，工具流入口语义内嵌。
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

/** 子代理状态卡：七态徽标 + 任务摘要 + 结果预览折叠 + error 红条（纯展示）+
 * 批 5 三字段（· N 工具 / 当前: xxx / N 个文件 +x −y——快照缺席不渲染）。 */
export function SubagentCard(props: SubagentCardProps) {
  const { subagent } = props;
  const [expanded, setExpanded] = useState(false);
  const meta = STATUS_META[subagent.status] ?? { label: subagent.status, badge: 'bg-[var(--muted)]' };
  // 归一 undefined→null（wire skip_serializing_if 省略 None 字段时运行时为
   // undefined——`!== null` 守卫放行导致 .length 崩，真机会话 01a250dc 实证）
  const result: string | null = subagent.resultPreview ?? null;
  const errorPreview: string | null = subagent.errorPreview ?? null;
  const foldable = result !== null && result.length > PREVIEW_FOLD;
  // 批 5 三字段（快照可选——统计面查询缺席/无事件时不渲染，视觉零噪音）
  const toolCount = subagent.toolCount ?? null;
  const currentTool: string | null = subagent.currentTool ?? null;
  const diff = subagent.diffStats ?? null;
  return (
    <div
      className="my-1.5 w-fit max-w-[88%] min-w-64 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-4 py-2 transition-colors duration-150 hover:border-[var(--border-hover)]"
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
        {/* 批 5：工具数 + 当前工具（参照 ChildAgentCard 头部「· N 工具 / 当前: xxx」
            同位形态——在途可见进度） */}
        {toolCount !== null && toolCount > 0 ? (
          <span
            data-testid="subagent-tool-count"
            className="shrink-0 font-mono text-xs tabular-nums text-[var(--muted)]"
            title="子代理已执行工具调用数"
          >
            · {toolCount} 工具
          </span>
        ) : null}
        {currentTool ? (
          <span
            data-testid="subagent-current-tool"
            className="min-w-0 truncate text-xs font-semibold text-[var(--doing)]"
            title={currentTool}
          >
            当前: {currentTool}
          </span>
        ) : null}
        {/* 批 5 diffStats（参照 live diffstat 同款：文件数灰/+绿/−红数字等宽）；
            有统计时右侧替代状态文字位 */}
        {diff && (diff.files > 0 || diff.additions > 0 || diff.deletions > 0) ? (
          <span
            data-testid="subagent-diffstats"
            className="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-xs font-semibold tabular-nums"
            title="写文件变更统计"
          >
            <span className="text-[var(--muted)]">{diff.files} 个文件</span>
            <span className="text-[var(--done)]">+{diff.additions}</span>
            <span className="text-[var(--error)]">−{diff.deletions}</span>
          </span>
        ) : (
          <span className="flex-1" />
        )}
        {/* 工具流入口（追加批 D 语义内嵌）：子会话隔离会话的消息流承载完整工具
         * 调用流（工具卡/diff 视图同款渲染） */}
        {/* 子会话页寻址用剥前缀的 child UUID（http-api 会话域 Path<Uuid> 不识别
            subagent- 前缀——带前缀跳转装载 404 实证）；新标签打开（父会话上下文
            不丢失，同页跳转被用户裁定不佳） */}
        <a
          href={`#/sessions/${subagent.sessionId.replace(/^subagent-/, '')}`}
          target="_blank"
          rel="noreferrer"
          className="shrink-0 rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-xs text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
          data-testid="subagent-session-link"
          title={`打开子会话 ${subagent.sessionId} 查看完整工具调用流`}
        >
          工具流 →
        </a>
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
