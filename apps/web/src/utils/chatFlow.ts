// 会话流渲染编排纯函数（分段 + 分组派生）：
// 轮次段切分 → 噪声过滤 → 相邻可分组工具调用合并折叠组。
// 分段/分组在虚拟化之前派生——派生后的数组直接喂 virtualizer（measureElement
// 动态测高支持组展开变高）。回放与流式两路 UiItem 经同一函数——同形铁律的
// 落地点（轮次段聚合呈现批：切段纯函数在 utils/turnSegments）。
import type { UiItem } from '@/state/chat';
import { isGroupableTool, isNoiseTool, type UiToolLike } from '@/utils/toolDisplay';
import {
  extractExchangeAnchors,
  splitTurnSegments,
  type ExchangeGroup,
} from '@/utils/turnSegments';

/** 段包装信息（轮次段容器）：segKey=段头 id；first/last=段内可视首末行（竖线
 * 圆角收口的渲染依据）。无段（lead 区/旧会话）缺席——平铺形态零破坏。 */
export interface SegWrap {
  segKey: string;
  first: boolean;
  last: boolean;
}

export type RenderItem =
  | { kind: 'single'; item: UiItem; key: string; wrap?: SegWrap }
  | { kind: 'toolGroup'; items: UiToolLike[]; key: string; wrap?: SegWrap }
  // 父子交互链胶囊（段内特化）：同对象 id 的 message_subagent/subagent_status
  // 轮询卡序列折叠为一行，点击展开逐卡
  | { kind: 'exchange'; group: ExchangeGroup; key: string; wrap?: SegWrap }
  | { kind: 'expand_segment'; segKey: string; hiddenCount: number; key: string; wrap?: SegWrap };

/** 同一工具项的全局序号 key（分组/单项都以组首项 id 锚定，重渲染稳定）。 */
function keyOf(item: UiItem): string {
  return item.id;
}

/** 派生选项：subagentNames=子代理实例 id → 显示名投影（ChatPage 从快照表
 * 注入——链胶囊名字派生的兜底源；缺席时链名只走 response.name）。 */
export interface DeriveOptions {
  subagentNames?: Record<string, string>;
  /** 展开态段 key 集合（MessageList 模块级 Map 派生——点击展开行写回） */
  expandedSegs?: Set<string>;
}

/**
 * 单一渲染流管线（lead 区与段内共用）：噪声过滤 → 父子链聚合 → 相邻折叠组。
 * first/last 以噪声过滤后的可视行序判定（wrap 的段内首末语义）；segKey 缺席
 * （lead 区）不产 wrap——平铺形态。链聚合先于折叠组——族内卡先摘除，剩余
 * 普通工具卡照常相邻折叠（两聚合器互不干扰：族外卡不进链、链内卡不进组）。
 */
function flowRows(
  rows: UiItem[],
  segKey: string | undefined,
  opts: DeriveOptions | undefined,
): RenderItem[] {
  const wrapFor = (firstIdx: number, lastIdx: number, total: number): SegWrap | undefined =>
    segKey
      ? { segKey, first: firstIdx === 0, last: lastIdx === total - 1 }
      : undefined;
  const out: RenderItem[] = [];
  // 噪声过滤先行（链/组都不吞噪声——内部工具对用户零信息量）
  const visible: UiItem[] = [];
  for (const item of rows) {
    if (item.kind === 'tool' && isNoiseTool(item.tool)) continue;
    visible.push(item);
  }
  // 父子交互链聚合（族内卡摘除，锚位落胶囊——下标是 visible 的下标）
  const anchors = extractExchangeAnchors(visible, opts?.subagentNames);
  const chained = new Set<string>();
  for (const g of anchors.values()) for (const c of g.cards) chained.add(c.id);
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
    // 链锚位：整链折叠为胶囊行（wrap 随锚行——胶囊是段容器成员）
    const group = anchors.get(i);
    if (group) {
      flush(i - 1);
      out.push({
        kind: 'exchange',
        group,
        key: group.cards[0]?.id ?? keyOf(item),
        wrap: wrapFor(i, i, visible.length),
      });
      continue;
    }
    // 链内非锚卡（已并入锚位胶囊）——跳过不落主流
    if (item.kind === 'tool' && chained.has(item.id)) continue;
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
 * 3. 每段内部：噪声过滤 → 父子链聚合（extractExchangeAnchors）→ 相邻可分组
 *    工具折叠（ask_user/screenshot 断组边界）。
 */
export function deriveRenderItems(items: UiItem[], opts?: DeriveOptions): RenderItem[] {
  const { lead, segs } = splitTurnSegments(items);
  const out: RenderItem[] = flowRows(lead, undefined, opts);
  for (const seg of segs) {
    // 段头行（turn_head 本体——first wrap，段容器竖线的起点；空段即 last）
    out.push({
      kind: 'single',
      item: seg.head,
      key: seg.key,
      wrap: { segKey: seg.key, first: true, last: seg.rows.length === 0 },
    });
    // 段内容钳制（对齐参照实现展开钮形态——用户裁定"默认有高度，点击展开"）：
    // 按**视觉权重**计（正文气泡/工具卡渲染高 ~80px 权重 2，exchange 胶囊/轻行
    // 权重 1——exchange 聚合把多卡折一行会压低行数口径，纯行数判不钳制是
    // 真机 01a2589e 未出展开钮根因）超过 SEG_CLAMP_WEIGHT 默认只保留前段行+
    // 展开行（底部中央向下箭头圆钮，ZCode 同款）；展开态由 MessageList 模块级
    // expandedSegs Map 承载（点击写回，虚拟化重挂不丢）。展开后全行渲染。
    // running 段不钳制（活动进行中要求全程可见——贴底跟随依赖）。
    const runningSeg = seg.head.state === 'running';
    const expanded =
      runningSeg || (opts?.expandedSegs ? opts.expandedSegs.has(seg.key) : false);
    // 视觉权重计（前缀累积到阈值即截断——保留前段完整行不切半）
    const weightOf = (it: UiItem): number =>
      it.kind === 'tool' || it.kind === 'interaction' ? 2 : 2;
    let acc = 0;
    let cutAt = -1;
    if (!runningSeg && !expanded) {
      for (let i = 0; i < seg.rows.length; i++) {
        const row = seg.rows[i];
        if (!row) continue;
        acc += weightOf(row);
        if (acc >= SEG_CLAMP_WEIGHT && i < seg.rows.length - 1) {
          cutAt = i + 1;
          break;
        }
      }
    }
    const rows = cutAt === -1 ? seg.rows : seg.rows.slice(0, cutAt);
    out.push(...flowRows(rows, seg.key, opts));
    if (cutAt !== -1) {
      // 展开行（段容器成员——wrap last，钳制截断处 last=true 竖线收口）
      out.push({
        kind: 'expand_segment',
        segKey: seg.key,
        hiddenCount: seg.rows.length - cutAt,
        key: `${seg.key}-expand`,
        wrap: { segKey: seg.key, first: false, last: true },
      });
    }
  }
  return out;
}

/** 段内容钳制行数（对齐参照实现展开钮形态——首屏几行+展开钮；超出部分点击
 * 展开行全量渲染）。running 段豁免（活动进行中全程可见）。 */
/** 段内容钳制视觉权重阈值（权重 2/行≈正文气泡或工具卡渲染高——阈值 6≈3 行
 * 高内容即钳制；exchange 聚合折行不压低口径）。 */
export const SEG_CLAMP_WEIGHT = 6;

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
