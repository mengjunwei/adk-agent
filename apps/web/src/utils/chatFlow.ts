// 会话流渲染编排纯函数（分段 + 分组派生）：
// 轮次段切分 → 噪声过滤 → 相邻可分组工具调用合并折叠组。
// 分段/分组在虚拟化之前派生——派生后的数组直接喂 virtualizer（measureElement
// 动态测高支持组展开变高）。回放与流式两路 UiItem 经同一函数——同形铁律的
// 落地点（轮次段聚合呈现批：切段纯函数在 utils/turnSegments）。
import type { UiItem } from '@/state/chat';
import { isGroupableTool, isNoiseTool, type UiToolLike } from '@/utils/toolDisplay';
import { splitTurnSegments } from '@/utils/turnSegments';

/** 段包装信息（轮次段容器）：segKey=段头 id；first/last=段内可视首末行（竖线
 * 圆角收口的渲染依据）。无段（lead 区/旧会话）缺席——平铺形态零破坏。 */
export interface SegWrap {
  segKey: string;
  first: boolean;
  last: boolean;
}

export type RenderItem =
  | { kind: 'single'; item: UiItem; key: string; wrap?: SegWrap }
  | { kind: 'toolGroup'; items: UiToolLike[]; key: string; wrap?: SegWrap };

/** 同一工具项的全局序号 key（分组/单项都以组首项 id 锚定，重渲染稳定）。 */
function keyOf(item: UiItem): string {
  return item.id;
}

/**
 * 单一渲染流管线（lead 区与段内共用）：噪声过滤 → 相邻折叠组。first/last 以
 * 噪声过滤后的可视行序判定（wrap 的段内首末语义）；segKey 缺席（lead 区）
 * 不产 wrap——平铺形态。
 */
function flowRows(rows: UiItem[], segKey: string | undefined): RenderItem[] {
  const wrapFor = (firstIdx: number, lastIdx: number, total: number): SegWrap | undefined =>
    segKey
      ? { segKey, first: firstIdx === 0, last: lastIdx === total - 1 }
      : undefined;
  const out: RenderItem[] = [];
  // 噪声过滤先行（内部工具对用户零信息量——组也不吞噪声）
  const visible: UiItem[] = [];
  for (const item of rows) {
    if (item.kind === 'tool' && isNoiseTool(item.tool)) continue;
    visible.push(item);
  }
  let buf: UiToolLike[] = [];
  let bufKey = '';
  let bufIdx = 0; // 组首行下标（wrap 的 first 判定锚）
  // 落位：lastIdx=组尾行下标（wrap 的 last 判定锚——截断时 i-1、流末时末行）
  const flush = (lastIdx: number) => {
    if (!buf.length) return;
    const w = wrapFor(bufIdx, lastIdx, visible.length);
    if (buf.length === 1) out.push({ kind: 'single', item: buf[0] as UiItem, key: bufKey, wrap: w });
    else out.push({ kind: 'toolGroup', items: buf.slice(), key: bufKey, wrap: w });
    buf = [];
    bufKey = '';
  };
  for (let i = 0; i < visible.length; i++) {
    const item = visible[i] as UiItem;
    if (item.kind === 'tool' && isGroupableTool(item)) {
      if (!buf.length) {
        bufKey = keyOf(item);
        bufIdx = i;
      }
      buf.push(item);
      continue;
    }
    flush(i - 1);
    out.push({ kind: 'single', item, key: keyOf(item), wrap: wrapFor(i, i, visible.length) });
  }
  flush(visible.length - 1);
  return out;
}

/**
 * 派生渲染流（轮次段聚合呈现批全管线）：
 * 1. 轮次段切分：turn_head 开段、其后行归段直到下一个 turn_head（utils/
 *    turnSegments.splitTurnSegments——参照 gvt 分段形态；无头旧会话全落 lead
 *    零破坏）；
 * 2. 段头 = turn_head 单行（first wrap）；段内行走 flowRows（wrap 标注首末）；
 * 3. 行内：噪声过滤 → 相邻可分组工具折叠（ask_user/screenshot 断组边界）。
 */
export function deriveRenderItems(items: UiItem[]): RenderItem[] {
  const { lead, segs } = splitTurnSegments(items);
  const out: RenderItem[] = flowRows(lead, undefined);
  for (const seg of segs) {
    // 段头行（turn_head 本体——first wrap，段容器竖线的起点；空段即 last）
    out.push({
      kind: 'single',
      item: seg.head,
      key: seg.key,
      wrap: { segKey: seg.key, first: true, last: seg.rows.length === 0 },
    });
    out.push(...flowRows(seg.rows, seg.key));
  }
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
