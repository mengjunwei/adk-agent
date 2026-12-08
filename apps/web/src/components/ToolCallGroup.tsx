import { useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import {
  activeGroupItem,
  allSettled,
  changeGroupFiles,
  failedCount,
  runningLabel,
  toolStatsText,
  type UiToolLike,
} from '@/utils/toolDisplay';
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
 * 工具调用折叠组：无卡片盒，组头是一行安静文本
 * （语义统计句），chevron hover 才显现；运行中且收起时组头嵌入当前活动行
 * （渐变流动文字）；组内失败数 pill 恒显（失败不许被折叠吞掉）；全完成 ✓；
 * 默认收起（运行中也不自动展开——进度由组头活动行传达），展开逐卡走左侧竖轨缩进；
 * 内容真溢出时上下边缘 scroll-mask 渐隐（JS 溢出检测驱动加类——静态 mask 会
 * 误伤不溢出的内容）；组内子卡隐藏图标与状态标记（inGroup——组头已承载）。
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
  // 运行中且收起：组头嵌当前活动行（展开后让位统计句，活动状态看子卡）
  const live = !open && !settled ? active : null;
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
    <div className="my-1.5 max-w-[88%]">
      <button
        type="button"
        className="group-head -ml-2 inline-flex max-w-full cursor-pointer items-center gap-2 rounded-[var(--radius-sm)] px-2 py-[3px] text-xs text-[var(--muted)] transition-colors duration-150 hover:bg-[var(--tool-head-hover)] hover:text-[var(--text-h)]"
        aria-expanded={open}
        data-testid="tool-group-head"
        onClick={() => toggleOpen()}
      >
        <span
          className={`min-w-0 truncate font-medium transition-colors duration-150 ${
            live || runningNoActive ? 'gradient-text' : ''
          }`}
          title={files && !open ? files.join('\n') : stats}
        >
          {live ? runningLabel(live.tool) : headText}
        </span>
        {/* 失败高调（折叠也不许吞掉失败）；成功静默对勾 */}
        {fails > 0 ? (
          <span
            className="shrink-0 rounded-full border border-[rgba(239,68,68,0.3)] bg-[rgba(239,68,68,0.14)] px-2 py-px text-[11px] font-bold text-[var(--error)]"
            data-testid="tool-group-fail-pill"
          >
            {fails} 失败
          </span>
        ) : (
          settled && (
            // title：✓/组头统计按调用类型计数，非真实写入效果核验（悬浮自释）
            <span
              className="shrink-0 text-xs font-bold leading-none text-[var(--done)]"
              title="已完成统计按调用类型计数，非写入效果核验"
            >
              ✓
            </span>
          )
        )}
        <span className={`chevron-quiet text-[10px] ${open ? 'expanded rotate-90' : ''}`}>▸</span>
      </button>
      {open ? (
        <div
          ref={bodyRef}
          className={`mx-0 my-1.5 ml-2 flex max-h-[520px] flex-col gap-2 overflow-y-auto border-l border-[var(--border)] pl-3.5 ${
            scrollable ? 'tool-scroll-mask' : ''
          }`}
          data-testid="tool-group-body"
        >
          {items.map((it, i) => (
            <ToolCard key={`${it.id}-${i}`} item={it as ToolCallItem} inGroup />
          ))}
        </div>
      ) : null}
    </div>
  );
}
