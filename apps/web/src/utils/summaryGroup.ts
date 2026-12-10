// 摘要组（对齐参照实现 Vhn 分组 / Jhn 活动项 / Khn 统计句 / Yhn 组头图标）展示
// 语义纯函数：相邻可归类行连成一组的判定、组内活动项、统计句与组头图标。
// 全部为纯函数——chatFlow 分组派生与 ToolCallGroup 渲染共用。
import type { ReasoningItem, UiItem } from '@/state/chat';
import {
  changeGroupFiles,
  classifyTool,
  isGroupableTool,
  toolStatsText,
  type UiToolLike,
} from '@/utils/toolDisplay';

/** 摘要组成员：可归类工具行或思考行。 */
export type GroupItem = UiToolLike | ReasoningItem;

/**
 * 行是否可进摘要组（参照 Vhn）：思考行与可归类工具行（查阅 / 执行 / 修改 /
 * 会话族）相邻连成一组；其余行独立且打断分组。子智能体启动行是 agentToolCall
 * ——不进组（调用方先行摘出）。
 */
export function isGroupableRow(it: UiItem): boolean {
  if (it.kind === 'reasoning') return true;
  return it.kind === 'tool' && isGroupableTool(it);
}

/** 成员是否在途：思考行流式中 / 工具行 running。 */
export function isGroupActive(it: GroupItem): boolean {
  return it.kind === 'reasoning' ? !!it.streaming : it.status === 'running';
}

/** 组内当前活动项（参照 Jhn：倒序找最后一个在途项）。 */
export function activeGroupRow(items: readonly GroupItem[]): GroupItem | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it && isGroupActive(it)) return it;
  }
  return null;
}

/** 组是否仍有在途成员。 */
export function groupRunning(items: readonly GroupItem[]): boolean {
  return items.some(isGroupActive);
}

/**
 * 组头统计句（参照 Khn）：工具成员按桶计数（执行桶含会话族）；组内无可计数
 * 工具（纯思考组）→「思考」。
 */
export function groupStatsText(items: readonly GroupItem[], completed: boolean): string {
  const tools = items.filter((it): it is UiToolLike => it.kind === 'tool');
  return toolStatsText(tools, completed) || '思考';
}

/** 组头图标优先级（参照 Yhn：shell 0 > 修改 2 > 执行 3 > 其余 4）。 */
function iconRank(tool: string): number {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  if (base === 'shell' || base === '执行命令') return 0;
  const bucket = classifyTool(tool);
  if (bucket === 'change') return 2;
  if (bucket === 'run') return 3;
  return 4;
}

/** 组头代表图标工具（参照 Yhn：优先级最高者）；纯思考组 → null（调用方回落大脑图标）。 */
export function groupIconTool(items: readonly GroupItem[]): string | null {
  let best: string | null = null;
  let bestRank = Number.POSITIVE_INFINITY;
  for (const it of items) {
    if (it.kind !== 'tool') continue;
    const rank = iconRank(it.tool);
    if (rank < bestRank) {
      bestRank = rank;
      best = it.tool;
    }
  }
  return best;
}

/**
 * 纯修改组的文件清单（参照 Xhn：整组全是修改类工具且路径可知才有——组头收起态
 * 显示文件清单）；含思考行 / 其他族 / 路径未知 → null。
 */
export function groupChangedFiles(items: readonly GroupItem[]): string[] | null {
  if (items.some((it) => it.kind !== 'tool' || classifyTool(it.tool) !== 'change')) return null;
  return changeGroupFiles(items as UiToolLike[]);
}
