// 子代理行式条目（形态重构批——对齐参照实现正文流行式条目形态）：assistant
// 正文之后每个子代理 = 一行轻量条目（状态图标 + 名称 + 状态灰字 + 任务描述
// 灰字单行截断），直接嵌消息流——卡片壳的 border 底色厚重感撤除（hover 浅底
// 承载行语义）。数据流不变：launches+adk_runs 事实源的只读投影渲染，GET 回读
// 装载（useSubagentSnapshots → subagents_loaded）+ SSE 四变体实时 upsert
// （reducer subagent_* 分支）——组件零内部状态（展开态除外），快照驱动纯展示。
// 行内保留批 5 进度元信息（· N 工具 / 当前: xxx / diffStats——在途可见）；
// 结果全文/error/工具流入口收进展开体（点击行 toggle——轻量行的详情承载）。
import { useState } from 'react';
import type { SubagentSnapshot } from '@/api/types';

/** 头部状态图标形态：loader=旋转加载环（运行中）/ check=✓（完成）/
 * error=错误图标（失败）/ dot=状态色圆点（排队/等待/停靠/取消兜底）。 */
type Glyph = 'loader' | 'check' | 'error' | 'dot';

/** 七态元数据（框架 SubagentStatus::as_str() camelCase 串 → 中文文案 + 色彩 +
 * 图标形态；ts-rs status 为 string——未知值兜灰，协议前向兼容）。行式条目态
 * 文案弱化为灰字（彩色徽标底撤除——状态由图标色 + 文字承载，对齐参照行的
 * 轻量形态）。导出供 SubagentSessionPanel 头部单源复用（双源漂移禁绝）。 */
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

export interface SubagentCardProps {
  subagent: SubagentSnapshot;
  /** 分屏触发回调（分屏交互批）：点击工具流入口上报整卡快照——宿主页（ChatPage）
   * 以 sessionId 写 URL query 开右侧子会话面板、以 name/status 填面板头。可选依赖：
   * 缺省时入口恒显，点击无副作用（未来非会话页复用不炸）。 */
  onOpenTools?: (subagent: SubagentSnapshot) => void;
}

/** 头部状态图标（lucide 风格内联 SVG 手绘三形态 + 圆点兜底）：loader=
 * LoaderCircle 开口圆环旋转（motion-safe 门控动画）/ check=对勾 / error=
 * 圆叉；dot 态回落状态色圆点。data-glyph 供测试断言图标语义。导出供
 * SubagentSessionPanel 头部单源复用（分屏交互批）。 */
export function StatusGlyphIcon(props: { glyph: Glyph; badge: string }) {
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
      className={`shrink-0 ${color}${glyph === 'loader' ? ' motion-safe:animate-spin' : ''}`}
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

/** 子代理行式条目：一行轻量条目（状态图标 + 名称 + 状态灰字 + ·N 工具 / 当前:
 * xxx / 任务描述灰字单行截断 / diffStats），点击行 toggle 展开体（任务/结果/
 * error 全文 + 工具流入口——结果/error/链接收进展开体的轻量承载）。 */
export function SubagentCard(props: SubagentCardProps) {
  const { subagent, onOpenTools } = props;
  const [expanded, setExpanded] = useState(false);
  const meta = subagentStatusMeta(subagent.status);
  // 归一 undefined→null（wire skip_serializing_if 省略 None 字段时运行时为
   // undefined——`!== null` 守卫放行导致 .length 崩，真机会话 01a250dc 实证）
  const result: string | null = subagent.resultPreview ?? null;
  const errorPreview: string | null = subagent.errorPreview ?? null;
  // 批 5 三字段（快照可选——统计面查询缺席/无事件时不渲染，视觉零噪音）
  const toolCount = subagent.toolCount ?? null;
  const currentTool: string | null = subagent.currentTool ?? null;
  const diff = subagent.diffStats ?? null;
  // 行点击 toggle（对齐参照行式交互：点击行展开详情——结果/链接在展开体内）。
  // 展开体内工具流入口 stopPropagation 保自身点击语义（点入口不误触收起）。
  const toggleExpanded = () => setExpanded((v) => !v);
  return (
    // 行式外壳（形态重构批）：卡片壳 border/bg 厚重感撤除——hover 浅底承载行
    // 语义，内边距收紧（px-2 py-1）；w-fit max-w-88% 保持消息流内轻量占位
    <div
      className="my-0.5 w-fit max-w-[88%] min-w-64 overflow-hidden rounded-[var(--radius-sm)] px-2 py-1 transition-colors duration-150 hover:bg-[var(--muted)]"
      data-testid="subagent-card"
    >
      {/* 行（图标+名称+状态灰字+·N 工具+当前工具+任务描述+diffStats；#id/轮数/
          子会话精简入 title 悬浮；select-none 防拖选误触） */}
      <div
        role="button"
        tabIndex={0}
        aria-expanded={expanded}
        onClick={toggleExpanded}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            toggleExpanded();
          }
        }}
        title={`#${subagent.id} · ${subagent.runs} 轮 · 子会话 ${subagent.sessionId}`}
        className="flex cursor-pointer select-none items-center gap-2"
        data-testid="subagent-head"
      >
        <StatusGlyphIcon glyph={meta.glyph} badge={meta.badge} />
        <span className="shrink-0 text-sm font-medium">{subagent.name}</span>
        {/* mode 徽标（fork Task 4 最小消费）：fork = 父会话历史复制；fresh
         * （缺省态）不渲染——视觉零噪音。未知值同 fresh 兜底不显。 */}
        {subagent.mode === 'fork' ? (
          <span
            data-testid="subagent-mode-badge"
            className="shrink-0 rounded border border-violet-500 px-1 py-px text-[11px] font-medium text-violet-600"
            title="fork：复制父会话历史启动"
          >
            Fork
          </span>
        ) : null}
        {/* 状态灰字（行式弱化——彩色徽标底撤除，状态由图标色 + 文案承载） */}
        <span
          data-testid="subagent-status-label"
          className="shrink-0 text-xs text-[var(--muted)]"
        >
          {meta.label}
        </span>
        {/* 批 5：工具数 + 当前工具（在途可见进度；行式行内保留——进度信号不
            收进展开体，展开态与非展开态都能看到在跑什么） */}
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
            className="max-w-44 min-w-0 truncate text-xs font-semibold text-[var(--doing)]"
            title={currentTool}
          >
            当前: {currentTool}
          </span>
        ) : null}
        {/* 任务描述（参照行式主体灰字：单行截断 + title 悬浮全文） */}
        <span
          className="min-w-0 flex-1 truncate text-xs text-[var(--muted-light)]"
          title={subagent.task}
        >
          {subagent.task}
        </span>
        {/* 批 5 diffStats（参照 live diffstat 同款：文件数灰/+绿/−红数字等宽） */}
        {diff && (diff.files > 0 || diff.additions > 0 || diff.deletions > 0) ? (
          <span
            data-testid="subagent-diffstats"
            className="flex shrink-0 items-center gap-1.5 font-mono text-xs font-semibold tabular-nums"
            title="写文件变更统计"
          >
            <span className="text-[var(--muted)]">{diff.files} 个文件</span>
            <span className="text-[var(--done)]">+{diff.additions}</span>
            <span className="text-[var(--error)]">−{diff.deletions}</span>
          </span>
        ) : null}
      </div>
      {expanded ? (
        // 展开体：任务全文 + 结果全文 + error 详情 + 工具流入口（行再点击收起；
        // 结果/error/链接收进展开体——行式轻量的详情承载）
        <div data-testid="subagent-body" className="mt-1 border-t border-[var(--border)] pl-6 pt-1">
          <p className="whitespace-pre-wrap text-xs text-[var(--muted-light)]">{subagent.task}</p>
          {result ? (
            <p className="mt-1 whitespace-pre-wrap text-xs text-[var(--muted-light)]">{result}</p>
          ) : null}
          {errorPreview ? (
            <p className="mt-1 whitespace-pre-wrap text-xs text-red-600" role="alert">
              {errorPreview}
            </p>
          ) : null}
          {/* 工具流入口（收进展开体——行内保持轻量；点击回调宿主开右侧子会话
              分屏面板，stopPropagation 保入口点击不误触行收起） */}
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onOpenTools?.(subagent);
            }}
            className="mt-1.5 shrink-0 cursor-pointer rounded-[var(--radius-sm)] px-1 py-0.5 text-xs text-[var(--muted)] transition-colors hover:text-[var(--accent)]"
            data-testid="subagent-session-link"
            title={`分屏查看子会话 ${subagent.sessionId} 的完整工具调用流`}
          >
            工具流 →
          </button>
        </div>
      ) : null}
    </div>
  );
}
