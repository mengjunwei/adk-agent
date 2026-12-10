import { useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import { failedCount } from '@/utils/toolDisplay';
import { ToolIcon } from '@/utils/toolIcon';
import {
  activeGroupRow,
  groupChangedFiles,
  groupIconTool,
  groupRunning,
  groupStatsText,
  type GroupItem,
} from '@/utils/summaryGroup';
import { Icon, ICON_BRAIN, ICON_CHEVRON_RIGHT } from '@/components/icons';
import { RollingText } from '@/components/RollingText';
import { ReasoningRow } from '@/components/ReasoningRow';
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

/**
 * 摘要组（对齐参照实现 uAn/Vhn/l2e——相邻的思考行与可归类工具行 ≥2 条折成一行）：
 * - 常态组头 = `代表图标（参照 Yhn 优先级；纯思考组回落大脑图标）+ 统计句
 *   （参照 Khn：「查阅 N 项，执行 N 命令，修改 N 文件」/ 完成态加「已」/ 纯思考组
 *   「思考」）+ chevron`；运行中无活动项的间隙态统计句自身渐变；
 * - **尾部运行组**（live：所在轮次在途且本组是轮次最后一行——参照 m）收起时
 *   组头改显**当前活动行的完整摘要**（工具行「⌨ 正在执行 <命令>」/ 思考行
 *   「正在思考 <尾行>」；无活动项显末行），随活动项切换竖向滚动——"轮播"推进感；
 * - 组内失败数徽标恒显（失败不许被折叠吞掉——用户裁定）；成功静默无对勾；
 * - 默认收起，展开体 = 左侧竖线的缩进列表（16 行高限内滚动），子行为普通
 *   工具行 / 思考行（隐藏前导图标——组头图标已承载）。
 * 内容真溢出时上下边缘 scroll-mask 渐隐（JS 溢出检测驱动加类——静态 mask 会
 * 误伤不溢出的内容）。
 */
export function ToolCallGroup(props: { items: GroupItem[]; live?: boolean }) {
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
  // m（参照 l2e）：本组是运行中轮次的尾部组
  const live = !!props.live;
  const active = activeGroupRow(items);
  const hasActive = active !== null;
  // 组头镜像的活动行（参照 l = c ?? o：活动项，无活动项取末行）
  const mirror: GroupItem | null = active ?? items[items.length - 1] ?? null;
  // 尾部运行组收起态：组头 = 活动行完整摘要（滚动切换）；其余态走图标 + 统计句
  const showMirror = live && !open && mirror !== null;
  // 统计句：非尾部运行组用完成态措辞（参照 d = !(taskRunning && 尾部组)）
  const stats = groupStatsText(items, !live);
  // 修改组收起态显示文件清单（单文件「已修改 a.ts」，多文件「已修改 a.ts、b.ts 等 N 个文件」）
  const files = showMirror ? null : groupChangedFiles(items);
  const collapsedText = files
    ? `${!live ? '已修改' : '修改'} ${
        files.length === 1 ? files[0] : `${files.slice(0, 2).join('、')} 等 ${files.length} 个文件`
      }`
    : stats;
  const headText = open ? stats : collapsedText;
  const fails = failedCount(items.filter((it): it is ToolCallItem => it.kind === 'tool'));
  // 运行中但无活动项（间隙态）：统计句上渐变
  const runningNoActive = live && !hasActive;
  const iconTool = groupIconTool(items);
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
      data-group-running={groupRunning(items) ? 'true' : undefined}
      data-group-live={live ? 'true' : undefined}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={open}
        aria-label={stats}
        data-testid="tool-group-head"
        data-summary-group-trigger=""
        onClick={() => toggleOpen()}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            toggleOpen();
          }
        }}
        className="group/tool-summary summary-hover-text flex w-fit max-w-full min-w-0 cursor-pointer items-center gap-2 text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
      >
        {showMirror && mirror ? (
          /* 尾部运行组收起态：当前活动行的完整摘要镜像（不可点——点击穿透到组头；
             随活动项切换竖向滚动，参照 l2e 的 ST(summary)） */
          <div
            className="pointer-events-none flex min-w-0 items-center"
            inert
            data-testid="tool-group-mirror"
          >
            <RollingText contentKey={mirror.id} contentRefreshVersion={mirror} enabled={live}>
              {mirror.kind === 'reasoning' ? (
                <ReasoningRow item={mirror} preview />
              ) : (
                <ToolCard item={mirror as ToolCallItem} preview />
              )}
            </RollingText>
          </div>
        ) : (
          <>
            <span
              data-summary-group-icon=""
              data-testid="tool-group-icon"
              className="flex size-4 shrink-0 items-center justify-center text-[var(--muted)] transition-colors group-hover/tool-summary:text-[var(--text)]"
            >
              {iconTool ? (
                <ToolIcon tool={iconTool} size={16} />
              ) : (
                <Icon size={16}>{ICON_BRAIN}</Icon>
              )}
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
          </>
        )}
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
            {items.map((it, i) =>
              it.kind === 'reasoning' ? (
                <ReasoningRow key={`${it.id}-${i}`} item={it} inGroup />
              ) : (
                // 组内工具成员运行期恒为完整 ToolCallItem（UiToolLike 是其结构子集）
                <ToolCard key={`${it.id}-${i}`} item={it as ToolCallItem} inGroup />
              ),
            )}
          </div>
        </div>
      ) : null}
    </div>
  );
}
