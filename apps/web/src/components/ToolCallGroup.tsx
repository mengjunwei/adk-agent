import { useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import {
  activeGroupItem,
  allSettled,
  changeGroupFiles,
  classifyTool,
  failedCount,
  toolStatsText,
  toolSummaryText,
  type UiToolLike,
} from '@/utils/toolDisplay';
import { ToolIcon } from '@/utils/toolIcon';
import { Icon, ICON_CHEVRON_RIGHT } from '@/components/icons';
import { ToolCard } from '@/components/ToolCard';

/**
 * 折叠组展开态记忆（模块级 Set 按组键——P1 审计 #3）：虚拟化卸载重挂后
 * useState 归零，"展开→滚动→滚回"组重新收起。组键=组首项 id（chatFlow
 * deriveRenderItems 的 bufKey 同源——组聚合稳定则键稳定）；会话切换由
 * ChatPage resetToolGroupExpandMemo 清空（ToolCard expandedCards 同款收口）。
 */
const expandedGroups = new Set<string>();

/** 清空折叠组展开态记忆（ChatPage 会话切换/卸载 cleanup 调用；测试隔离同用）。 */
export function resetToolGroupExpandMemo(): void {
  expandedGroups.clear();
}

/** 组头代表图标（参照实现：修改 > 执行 > 查阅优先级取代表性工具图标）。 */
function representativeTool(items: UiToolLike[]): string {
  const firstOf = (bucket: 'change' | 'run' | 'explore') =>
    items.find((it) => classifyTool(it.tool) === bucket)?.tool;
  return firstOf('change') ?? firstOf('run') ?? firstOf('explore') ?? items[0]?.tool ?? '';
}

/**
 * 工具调用折叠组（对齐参照实现 l2e/uAn 摘要组——连续 ≥2 条同类工作行折成一行）：
 * 组头 = `代表性图标 + 统计句（「已查阅 2 项，已执行 3 命令」）+ chevron`；
 * 运行中且收起时组头追加当前活动行的摘要文本（渐变流动文字——参照 ST 活动行）；
 * 无活动项的间隙态由统计句自身渐变；组内失败数徽标恒显（失败不许被折叠吞掉）；
 * 成功静默无对勾；默认收起，展开体 = 左侧竖线的缩进列表（16 行高限内滚动），
 * 子行为普通工具行（隐藏前导图标——组头图标已承载）。
 * 内容真溢出时上下边缘 scroll-mask 渐隐（JS 溢出检测驱动加类——静态 mask 会
 * 误伤不溢出的内容）。
 */
export function ToolCallGroup(props: { items: UiToolLike[] }) {
  const { items } = props;
  // 组恒收起：运行中也不自动展开，用户点开才看全部子卡。展开态经模块级
  // expandedGroups 记忆（P1 审计 #3）：初始化读取 + toggle 写回，虚拟化卸载
  // 重挂不再归零（组键=组首项 id——空数组不可达，deriveRenderItems 只在有
  // 内容时落组）
  const groupKey = items[0]?.id ?? '';
  const [open, setOpen] = useState(() => expandedGroups.has(groupKey));
  const toggleOpen = () => {
    setOpen((v) => {
      if (v) expandedGroups.delete(groupKey);
      else expandedGroups.add(groupKey);
      return !v;
    });
  };
  const settled = allSettled(items as ToolCallItem[]);
  const fails = failedCount(items);
  const active = activeGroupItem(items as ToolCallItem[]);
  // 统计句：进行中「查阅/执行/修改」、完成「已查阅/已执行/已修改」；全不可分类回落
  const stats = toolStatsText(items, settled) || `${items.length} 个工具调用`;
  // 修改组收起态显示文件清单（单文件「已修改 a.ts」，多文件「已修改 a.ts、b.ts 等 N 个文件」）
  const files = changeGroupFiles(items);
  const collapsedText = files
    ? `${settled ? '已修改' : '修改'} ${
        files.length === 1 ? files[0] : `${files.slice(0, 2).join('、')} 等 ${files.length} 个文件`
      }`
    : stats;
  const headText = open ? stats : collapsedText;
  // 运行中且收起：组头嵌当前活动行的摘要文本（命令 / 文件名 / 查找 pattern——
  // 无摘要文本回落工具名），展开后让位统计句
  const live = !open && !settled ? active : null;
  const liveText = live
    ? toolSummaryText(live.tool, live.args).text ||
      ((live.tool ?? '').trim().split(' · ')[0] ?? '') ||
      '执行中'
    : '';
  // 运行中但无活动项（间隙态）：统计句上渐变
  const runningNoActive = !settled && !active;
  // scroll-mask 仅在内容真溢出时启用（jsdom 无布局 scrollHeight 恒 0 → 恒不启用）。
  // 测量必须等展开后的真实布局——放 rAF 帧回调（setState 不落 effect body 同步路径）
  const bodyRef = useRef<HTMLDivElement>(null);
  const [scrollable, setScrollable] = useState(false);
  useEffect(() => {
    if (!open) {
      const id = requestAnimationFrame(() => setScrollable(false));
      return () => cancelAnimationFrame(id);
    }
    const id = requestAnimationFrame(() => {
      const el = bodyRef.current;
      setScrollable(!!el && el.scrollHeight > el.clientHeight + 2);
    });
    return () => cancelAnimationFrame(id);
  }, [open, items.length]);

  return (
    <div
      className="min-w-0"
      data-testid="tool-group"
      data-group-running={settled ? undefined : 'true'}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={open}
        aria-label={stats}
        data-testid="tool-group-head"
        onClick={() => toggleOpen()}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            toggleOpen();
          }
        }}
        className="group-head group/tool-summary summary-hover-text flex w-fit max-w-full min-w-0 cursor-pointer items-center gap-2 text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
      >
        <span
          data-summary-group-icon=""
          className="flex size-4 shrink-0 items-center justify-center text-[var(--muted)] transition-colors group-hover/tool-summary:text-[var(--text)]"
        >
          <ToolIcon tool={representativeTool(items)} size={16} />
        </span>
        <span
          data-testid="tool-group-stats"
          title={files && !open ? files.join('\n') : stats}
          className={`min-w-0 truncate text-[var(--muted)] transition-colors duration-150 ${
            runningNoActive ? 'gradient-text' : ''
          }`}
        >
          {headText}
        </span>
        {live ? (
          <span
            className="pointer-events-none flex min-w-0 items-center"
            data-testid="tool-group-live"
          >
            <span className="gradient-text min-w-0 truncate">{liveText}</span>
          </span>
        ) : null}
        {/* 失败高调（折叠也不许吞掉失败）；成功静默无标记 */}
        {fails > 0 ? (
          <span
            data-testid="tool-group-fail-pill"
            data-summary-preserve-color=""
            className="shrink-0 rounded border border-[var(--border)] bg-[var(--error-dim)] px-1.5 py-0.5 text-[10px] leading-none text-[var(--error)]"
          >
            {fails} 失败
          </span>
        ) : null}
        <Icon
          testId="tool-group-chevron"
          className={`size-4 shrink-0 text-[var(--muted)] opacity-0 transition-transform transition-opacity duration-200 ease-out will-change-transform group-hover/tool-summary:opacity-100 group-focus-visible/tool-summary:opacity-100${
            open ? ' rotate-90' : ' rotate-0'
          }`}
        >
          {ICON_CHEVRON_RIGHT}
        </Icon>
      </div>
      {open ? (
        <div className="mt-2 max-h-[calc(16lh+120px)] overflow-y-auto text-sm leading-5">
          <div
            ref={bodyRef}
            className={`relative ml-2 flex flex-col gap-2 pl-4 before:absolute before:inset-y-0 before:left-0 before:border-l before:border-[var(--border)] ${
              scrollable ? 'tool-scroll-mask' : ''
            }`}
            data-testid="tool-group-body"
          >
            {items.map((it, i) => (
              <ToolCard key={`${it.id}-${i}`} item={it as ToolCallItem} inGroup />
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}
