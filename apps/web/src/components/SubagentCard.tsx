// 子代理来源标注条目（形态重构批 + 组件代码级规格修正——对齐参照实现正文流
// 形态）：assistant 正文之后每个子代理 = 来源标注整行 + 正文的轻量条目，直接
// 嵌消息流——卡片壳/徽标/卡片头全部撤除（不加大壳）。标注行形态锚（参照组件
// 实证类串）：block w-full 整行、subtle 灰字；title 三态「来自子智能体：{agent}
// · {task}」。
// 数据流不变：launches+adk_runs 事实源的只读投影渲染，GET 回读装载
// （useSubagentSnapshots → subagents_loaded）+ SSE 四变体实时 upsert（reducer
// subagent_* 分支）。
// 行点击 = 开子会话分屏（规格 4 参照交互：点条目 → 右侧分栏）。批 5 进度元信息
// （状态灰字/· N 工具/当前: xxx/diffStats）收标注行下元信息行（小字弱化——在途可见）。
// 分屏面板渲染适配批两处体量收口（真机 01a2589e 实证数千字直出刷屏 + 根级
// flex 挤压连带面板塌缩）：
// - task 标注行两行截断（line-clamp）——标注行是"来自子智能体"摘要行不是正文
//   墙，task 全文 hover title 在场可查；
// - result 预览正文折叠（展开/收起）——completed 报告常数千字（SubagentNoticeCard
//   BODY_FOLD 同款手法同阈值），默认收起防刷屏。
import { useState } from 'react';
import type { SubagentSnapshot } from '@/api/types';

/** 头部状态图标形态：loader=旋转加载环（运行中）/ check=✓（完成）/
 * error=错误图标（失败）/ dot=状态色圆点（排队/等待/停靠/取消兜底）。 */
type Glyph = 'loader' | 'check' | 'error' | 'dot';

/** 七态元数据（框架 SubagentStatus::as_str() camelCase 串 → 中文文案 + 色彩 +
 * 图标形态；ts-rs status 为 string——未知值兜灰，协议前向兼容）。条目态文案
 * 弱化为灰字小字（参照来源标注行的 subtle 形态——状态由图标色 + 文字承载）。
 * 导出供 SubagentSessionPanel 头部单源复用（双源漂移禁绝）。 */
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
  /** 分屏触发回调（分屏交互批 + 规格修正：整行点击上报快照——宿主页（ChatPage）
   * 以 sessionId 写 URL query 开右侧子会话面板。可选依赖：缺省时点击无副作用
   * （未来非会话页复用不炸）。 */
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
      className={`mt-0.5 shrink-0 ${color}${glyph === 'loader' ? ' motion-safe:animate-spin' : ''}`}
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

/** 子代理来源标注条目：标注整行（状态图标 + 「来自子智能体：{name} · {task}」
 * subtle 灰字可换行）+ 元信息行（状态灰字/Fork/·N 工具/当前: xxx/diffStats 小字）
 * + 正文（result 预览可直接在场）+ error 红字。整行点击开子会话分屏。 */
/** result 预览折叠阈值：completed 报告常为数千字全文投影（真机 01a2589e 实证
 * 2374-3200 字直出刷屏），超长默认收起——SubagentNoticeCard BODY_FOLD 同款手法
 * 同阈值（两处折叠口径一致）。 */
const RESULT_FOLD = 400;

export function SubagentCard(props: SubagentCardProps) {
  const { subagent, onOpenTools } = props;
  const meta = subagentStatusMeta(subagent.status);
  // result 预览折叠态（长文默认收起——展开后全文在场）
  const [expanded, setExpanded] = useState(false);
  // 归一 undefined→null（wire skip_serializing_if 省略 None 字段时运行时为
   // undefined——`!== null` 守卫放行导致 .length 崩，真机会话 01a250dc 实证）
  const result: string | null = subagent.resultPreview ?? null;
  const errorPreview: string | null = subagent.errorPreview ?? null;
  const resultText = result?.trim() ?? '';
  const foldable = resultText.length > RESULT_FOLD;
  const shownResult = foldable && !expanded ? resultText.slice(0, RESULT_FOLD) : resultText;
  // 批 5 三字段（快照可选——统计面查询缺席/无事件时不渲染，视觉零噪音）
  const toolCount = subagent.toolCount ?? null;
  const currentTool: string | null = subagent.currentTool ?? null;
  const diff = subagent.diffStats ?? null;
  return (
    // 条目外壳（规格修正：不加大壳——全宽整行无 border/bg/hover 底，行即入口）
    <div className="my-1 w-full" data-testid="subagent-card">
      {/* 来源标注整行（参照组件实证类串：w-full 整行 + whitespace-normal 可
          换行 + anywhere 断行 + subtle 灰字；title 三态「来自子智能体：{agent}
          · {task}」；role=button 键盘可达——Enter/Space 开分屏） */}
      <div
        role="button"
        tabIndex={0}
        onClick={() => onOpenTools?.(subagent)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            onOpenTools?.(subagent);
          }
        }}
        title={`来自子智能体：${subagent.agent} · ${subagent.task}`}
        className="flex w-full min-w-0 cursor-pointer select-none items-start gap-2 rounded-[var(--radius-sm)] text-left transition-colors duration-150 hover:bg-[var(--muted)]"
        data-testid="subagent-session-link"
      >
        <StatusGlyphIcon glyph={meta.glyph} badge={meta.badge} />
        <div className="min-w-0 flex-1">
          {/* 标注行主体（subtle 整行摘要——task 两行截断：标注行是「来自子智能体」
              摘要行不是正文墙，数千字 task 全文直出刷屏实证差评；全文 hover title
              在场可查。display 交给 line-clamp 自带 -webkit-box——显式 block 类
              会覆盖 clamp 的盒模型致截断失效） */}
          <span
            className="w-full min-w-0 basis-full [overflow-wrap:anywhere] line-clamp-2 text-sm font-normal text-[var(--muted-light)]"
          >
            来自子智能体：{subagent.name} · {subagent.task}
          </span>
          {/* 元信息行（小字弱化：状态灰字 + Fork 徽标 + 批 5 进度三字段——
              在途可见进度信号不折叠） */}
          <span className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-[var(--muted)]">
            <span data-testid="subagent-status-label">{meta.label}</span>
            {subagent.mode === 'fork' ? (
              <span
                data-testid="subagent-mode-badge"
                className="rounded border border-violet-500 px-1 py-px text-[11px] font-medium text-violet-600"
                title="fork：复制父会话历史启动"
              >
                Fork
              </span>
            ) : null}
            {toolCount !== null && toolCount > 0 ? (
              <span
                data-testid="subagent-tool-count"
                className="font-mono tabular-nums"
                title="子代理已执行工具调用数"
              >
                · {toolCount} 工具
              </span>
            ) : null}
            {currentTool ? (
              <span
                data-testid="subagent-current-tool"
                className="min-w-0 max-w-44 truncate font-semibold text-[var(--doing)]"
                title={currentTool}
              >
                当前: {currentTool}
              </span>
            ) : null}
            {diff && (diff.files > 0 || diff.additions > 0 || diff.deletions > 0) ? (
              <span
                data-testid="subagent-diffstats"
                className="flex items-center gap-1.5 font-mono font-semibold tabular-nums"
                title="写文件变更统计"
              >
                <span>{diff.files} 个文件</span>
                <span className="text-[var(--done)]">+{diff.additions}</span>
                <span className="text-[var(--error)]">−{diff.deletions}</span>
              </span>
            ) : null}
          </span>
          {/* 正文（子代理最近一轮最终答案预览——「标注行 + 元信息行 + 正文」
              分区形态；whitespace-normal + anywhere 断行；超长折叠展开/收起
              ——数千字报告全文直出刷屏实证差评，BODY_FOLD 同款手法） */}
          {shownResult ? (
            <span className="mt-1 block whitespace-normal [overflow-wrap:anywhere] text-xs text-[var(--muted-light)]">
              {shownResult}
              {foldable && !expanded ? '…' : null}
              {foldable ? (
                <button
                  type="button"
                  data-testid="subagent-result-toggle"
                  className="mt-1 block text-xs text-[var(--accent)]"
                  onClick={(e) => {
                    // 折叠钮不触发行点击（行点击 = 开分屏——钮是文本操作语义）
                    e.stopPropagation();
                    setExpanded(!expanded);
                  }}
                  onKeyDown={(e) => e.stopPropagation()}
                >
                  {expanded ? '收起' : `展开全文（${resultText.length} 字）`}
                </button>
              ) : null}
            </span>
          ) : null}
          {/* 失败/取消原因红条（errorPreview——1024B clip 预览，alert 语义） */}
          {errorPreview ? (
            <span
              className="mt-1 block whitespace-normal [overflow-wrap:anywhere] text-xs text-red-600"
              role="alert"
            >
              {errorPreview}
            </span>
          ) : null}
        </div>
      </div>
    </div>
  );
}
