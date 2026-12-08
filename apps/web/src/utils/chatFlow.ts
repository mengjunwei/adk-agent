// 会话流渲染编排纯函数（分组派生）：
// 噪声过滤 → 相邻可分组工具调用合并折叠组。分组在虚拟化之前派生——
// 分组后的数组直接喂 virtualizer（measureElement 动态测高支持组展开变高）。
import type { UiItem } from '@/state/chat';
import { isGroupableTool, isNoiseTool, type UiToolLike } from '@/utils/toolDisplay';

export type RenderItem =
  | { kind: 'single'; item: UiItem; key: string }
  | { kind: 'toolGroup'; items: UiToolLike[]; key: string };

/** 同一工具项的全局序号 key（分组/单项都以组首项 id 锚定，重渲染稳定）。 */
function keyOf(item: UiItem): string {
  return item.id;
}

/**
 * 派生渲染流：
 * 1. 噪声过滤：内部工具（env_probe / get_context_remaining）不渲染——清单见
 *    utils/toolDisplay.ts NOISE_TOOLS 注释；
 * 2. 相邻可分组工具调用（连续、中间无其他类项隔断）合并为一个 toolGroup；
 *    ask_user / screenshot 等独立项自行断开分组边界（isGroupableTool=false）。
 */
export function deriveRenderItems(items: UiItem[]): RenderItem[] {
  const out: RenderItem[] = [];
  let buf: UiToolLike[] = [];
  let bufKey = '';
  const flush = () => {
    if (!buf.length) return;
    if (buf.length === 1) out.push({ kind: 'single', item: buf[0] as UiItem, key: bufKey });
    else out.push({ kind: 'toolGroup', items: buf.slice(), key: bufKey });
    buf = [];
    bufKey = '';
  };
  for (const item of items) {
    // 噪声工具：对用户无信息量，整条不渲染（流式与回放统一在此收口）
    if (item.kind === 'tool' && isNoiseTool(item.tool)) continue;
    if (item.kind === 'tool' && isGroupableTool(item)) {
      if (!buf.length) bufKey = keyOf(item);
      buf.push(item);
      continue;
    }
    flush();
    out.push({ kind: 'single', item, key: keyOf(item) });
  }
  flush();
  return out;
}

/** 轮次头已工作时长格式化（对齐参照实现 chat.history.duration 令牌——时/分/秒
 * 中文单位、高位段优先、秒仅末位段带）：45 → "45 秒"、185 → "3 分 5 秒"、
 * 3725 → "1 时 2 分"。不足 1 秒计 "1 秒内"。 */
export function formatWorkDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 1000) return '1 秒内';
  const totalSec = Math.round(ms / 1000);
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  const parts: string[] = [];
  if (h > 0) parts.push(`${h} 时`);
  if (m > 0) parts.push(`${m} 分`);
  if (s > 0 && h === 0) parts.push(`${s} 秒`);
  return parts.join(' ') || '1 秒内';
}
