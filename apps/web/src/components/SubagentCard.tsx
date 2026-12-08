// 子代理状态卡（subagent P3 Task 6 + 后端联动批 5 三字段 + 样式对齐批）：
// launches+adk_runs 事实源的只读投影渲染。数据流：GET 回读装载（useSubagentSnapshots
// → subagents_loaded）+ SSE 三变体实时 upsert（reducer subagent_* 分支）——组件
// 零内部状态（展开态除外），快照驱动纯展示。
// 样式对齐参照 ChildAgentCard：头部行状态图标（运行中=旋转加载/完成=✓/失败=错误
// 图标/其余=状态色圆点）+ 紧凑排布（图标+名称+徽标+·N 工具+当前工具+spacer+
// diffStats+状态标记）；点击头部 toggle 展开/收起（展开体=任务全文+结果全文+
// error 详情；收起态=task 摘要+结果预览截断——独立「展开结果」按钮语义并入头部）。
import { useState } from 'react';
import type { SubagentSnapshot } from '@/api/types';

/** 头部状态图标形态：loader=旋转加载环（运行中）/ check=✓（完成）/
 * error=错误图标（失败）/ dot=状态色圆点（排队/等待/停靠/取消兜底）。 */
type Glyph = 'loader' | 'check' | 'error' | 'dot';

/** 七态徽标元数据（框架 SubagentStatus::as_str() camelCase 串 → 中文文案 +
 * 色彩 + 图标形态；ts-rs status 为 string——未知值兜灰，协议前向兼容）。
 * 导出供 SubagentSessionPanel 头部单源复用（分屏交互批——双源漂移禁绝）。 */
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

/** 结果预览折叠窗长度：超过即默认折叠（点击头部展开看全文）。 */
const PREVIEW_FOLD = 120;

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

/** 子代理状态卡：状态图标 + 七态徽标 + 头部点击 toggle 展开（任务/结果/error
 * 全文）+ 批 5 三字段（· N 工具 / 当前: xxx / N 个文件 +x −y——快照缺席不渲染）。 */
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
  // 头部 toggle（对齐参照：点击头部行切换展开——非独立按钮）。工具流入口
  // stopPropagation 保自身点击语义（点入口不误触 toggle，分屏回调独立）。
  const toggleExpanded = () => setExpanded((v) => !v);
  return (
    <div
      className="my-1.5 w-fit max-w-[88%] min-w-64 overflow-hidden rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-4 py-2 transition-colors duration-150 hover:border-[var(--border-hover)]"
      data-testid="subagent-card"
    >
      {/* 头部行（紧凑排布：图标+名称+徽标+·N 工具+当前工具+spacer+diffStats+
          状态标记+工具流；#id/轮数精简入 title 悬浮；select-none 防拖选误触） */}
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
        {/* 工具流入口（语义内嵌头部行）：点击回调宿主开右侧子会话分屏面板
         *（完整工具调用流——工具卡/diff 视图同款渲染）；stopPropagation 保入口
         * 点击不误触头部 toggle */}
        {/* 分屏交互批（用户裁定：对齐参照实现分屏形态——撤跳页/新标签）：原
            <a target=_blank> 跳子会话页（c125be1）改按钮回调，URL 同步与面板
            装配由宿主 ChatPage 承担（?child=<快照 sessionId> 刷新保持） */}
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onOpenTools?.(subagent);
          }}
          className="shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-xs text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
          data-testid="subagent-session-link"
          title={`分屏查看子会话 ${subagent.sessionId} 的完整工具调用流`}
        >
          工具流 →
        </button>
      </div>
      {expanded ? (
        // 展开体：任务全文 + 结果全文 + error 详情（头部再点击收起）
        <div data-testid="subagent-body">
          <p className="mt-1 whitespace-pre-wrap text-xs text-[var(--muted-light)]">{subagent.task}</p>
          {result ? (
            <p className="mt-1 whitespace-pre-wrap text-xs text-[var(--muted-light)]">{result}</p>
          ) : null}
          {errorPreview ? (
            <p className="mt-1 whitespace-pre-wrap text-xs text-red-600" role="alert">
              {errorPreview}
            </p>
          ) : null}
        </div>
      ) : (
        <>
          {/* 收起态：任务摘要 + 结果预览截断（单行——全文走头部展开） */}
          <p className="mt-1 truncate text-xs text-[var(--muted-light)]" title={subagent.task}>
            {subagent.task}
          </p>
          {result ? (
            <p className="mt-1 truncate text-xs text-[var(--muted-light)]">{result.slice(0, PREVIEW_FOLD)}</p>
          ) : null}
          {/* 失败/取消原因红条（errorPreview——1024B clip 预览，收起单行截断） */}
          {errorPreview ? (
            <p className="mt-1 truncate text-xs text-red-600" role="alert">
              {errorPreview}
            </p>
          ) : null}
        </>
      )}
    </div>
  );
}
