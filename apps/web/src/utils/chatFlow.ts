// 会话流渲染编排纯函数（轮次模型 + 分组派生）——对齐参照实现 v4 会话时间线
// 轮次单元（TAn section / yAn 段）：一个轮次 = 用户输入行在前 → 状态头
// 「已工作 N 秒 ›」→ 折叠历史 → 最新助手正文（恒显）。完成的轮次把中间过程
// （工具卡/交互卡/中间正文）折进状态头后面，只留最终回复；运行中的轮次与
// 无最终正文的轮次默认全量展开（参照 assistantHistoryDefaultOpen 判定：末轮
// 在途 / 单段无最新正文且有工作行 → 默认展开，状态头不出折叠箭头）。
// 分段/分组在虚拟化之前派生——派生后的数组直接喂 virtualizer（measureElement
// 动态测高支持组展开变高）。回放与流式两路 UiItem 经同一函数——同形铁律的
// 落地点（切段纯函数在 utils/turnSegments）。
import type { UiItem } from '@/state/chat';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { isGroupableTool, isNoiseTool, type UiToolLike } from '@/utils/toolDisplay';
import {
  extractExchangeAnchors,
  splitTurnSegments,
  type ExchangeGroup,
  type TurnSegment,
} from '@/utils/turnSegments';

/** 段内行落位（参照 yAn 段内序）。虚拟化逐行渲染下每行自带落位信息——宿主
 * 按 gap/last 施加行距（参照 section gap-5 / pt-14 / pb-5）。 */
export interface SegWrap {
  segKey: string;
  /** user=段首用户输入（状态头之前）/ head=状态头 / history=折叠历史 /
   *  final=最新助手正文及其后的恒显行 */
  role: 'user' | 'head' | 'history' | 'final';
  /** 与上一行的行距：text=段内兄弟行距 20px（参照段 className 的兄弟 mt-5）；
   *  work=相邻工作行 12px（参照 [data-conversation-work-items]>*+* 的
   *  padding-top）；none=轮次首行（宿主施加 section 的 pt-14） */
  gap: 'none' | 'text' | 'work';
  /** 轮次末行（参照 section pb-5 收口） */
  last: boolean;
  /** 状态头可折叠：存在可由用户开合的历史行时为 true（出折叠箭头、可点）；
   *  无历史/运行中/历史含错误行（默认展开）为 false（参照 _An 的 collapsible
   *  条件——onOpenChange 缺席的头不可点、不出箭头） */
  collapsible: boolean;
}

export type RenderItem =
  | { kind: 'single'; item: UiItem; key: string; wrap?: SegWrap }
  | { kind: 'toolGroup'; items: UiToolLike[]; key: string; wrap?: SegWrap }
  // 父子交互链胶囊（段内特化）：同对象 id 的 message_subagent/subagent_status
  // 轮询卡序列折叠为一行，点击展开逐卡
  | { kind: 'exchange'; group: ExchangeGroup; key: string; wrap?: SegWrap }
  // 运行中轮次的流尾工作状态行「工作中 N 秒」（参照实现 loading slot 行）——
  // 运行中不出状态头（状态头仅完成后渲染），在途时长由本行承载
  | { kind: 'working'; key: string; startedAt?: number; wrap?: SegWrap };

/** 同一工具项的全局序号 key（分组/单项都以组首项 id 锚定，重渲染稳定）。 */
function keyOf(item: UiItem): string {
  return item.id;
}

/** 派生选项：subagentNames=子代理实例 id → 显示名投影（ChatPage 从快照表
 * 注入——链胶囊名字派生的兜底源；缺席时链名只走 response.name）。 */
export interface DeriveOptions {
  subagentNames?: Record<string, string>;
  /** 历史展开态段 key 集合（MessageList 模块级 Map 派生——点击状态头写回） */
  expandedSegs?: Set<string>;
  /** 末轮在途（无显式轮次头的流由宿主注入——分屏面板按子代理快照状态；
   *  缺省按行内 streaming / 在途工具推断，间隙态会短暂回落 done） */
  lastTurnRunning?: boolean;
  /** 在途起点（ms）：流尾工作状态行的实时计时兜底源（轮次头无 startedAt 时
   *  ——分屏面板按子代理快照 createdAt 注入） */
  runningSince?: number;
}

/**
 * 单一渲染流管线（lead 区与段内共用）：噪声过滤 → 父子链聚合 → 相邻折叠组。
 * 链聚合先于折叠组——族内卡先摘除，剩余普通工具卡照常相邻折叠（两聚合器
 * 互不干扰：族外卡不进链、链内卡不进组）。
 */
function flowRows(rows: UiItem[], opts: DeriveOptions | undefined): RenderItem[] {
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
  const flush = () => {
    if (!buf.length) return;
    if (buf.length === 1) out.push({ kind: 'single', item: buf[0] as UiItem, key: bufKey });
    else out.push({ kind: 'toolGroup', items: buf.slice(), key: bufKey });
    buf = [];
    bufKey = '';
  };
  for (let i = 0; i < visible.length; i++) {
    const item = visible[i] as UiItem;
    // 链锚位：整链折叠为胶囊行
    const group = anchors.get(i);
    if (group) {
      flush();
      out.push({ kind: 'exchange', group, key: group.cards[0]?.id ?? keyOf(item) });
      continue;
    }
    // 链内非锚卡（已并入锚位胶囊）——跳过不落主流
    if (item.kind === 'tool' && chained.has(item.id)) continue;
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

/** 用户输入行（参照 userInput）——子代理通知行虽落 user 角色但不是用户输入。 */
function isUserRow(it: UiItem): boolean {
  return it.kind === 'message' && it.role === 'user' && !parseSubagentNotice(it.text);
}
/** 行列末尾连续的用户输入行数（实时路径：用户消息先落、轮次头后插——它们是
 *  下一轮的用户输入）。 */
function trailingUserCount(rows: UiItem[]): number {
  let n = 0;
  while (n < rows.length && isUserRow(rows[rows.length - 1 - n] as UiItem)) n++;
  return n;
}
/** 最新助手正文（参照 latest assistantText 行）：恒显尾区的锚。 */
function isAssistantText(it: UiItem): boolean {
  return it.kind === 'message' && it.role === 'assistant' && !!it.text;
}
/** 工作行（工具卡/折叠组/链胶囊/产物/交互卡）——相邻时行距收紧为 12px。 */
function isWorkRow(row: RenderItem): boolean {
  if (row.kind === 'working') return false; // 状态行按正文行距排
  if (row.kind !== 'single') return true;
  const kind = row.item.kind;
  return kind === 'tool' || kind === 'artifact' || kind === 'interaction';
}
function isErrorRow(row: RenderItem): boolean {
  return row.kind === 'single' && row.item.kind === 'run_error';
}

/**
 * 轮次段派生（参照 TAn + yAn 的行序与默认开合）：
 * 1. 段首连续的用户输入行提到状态头之前（参照 userInput 行渲染在段之前）；
 * 2. 状态头 = turn_head 单行；
 * 3. 正文区一次过 flowRows（折叠/展开两态同一条聚合管线——链聚合跨正文行
 *    不因折叠而拆链），最新助手正文行是唯一恒显的正文行，其前/其后的工作行
 *    与中间正文都是可折叠历史（参照 assistantHistory + work rows 折进状态头）；
 * 4. 默认展开：运行中 / 无最新正文（参照规则：单段无最新正文且有工作行）；
 *    错误行恒显（错误不折叠——信息不丢）；否则收起，点击状态头展开。
 */
function segmentRows(seg: TurnSegment, opts: DeriveOptions | undefined): RenderItem[] {
  const running = seg.head.state === 'running';
  let userCount = 0;
  while (userCount < seg.rows.length && isUserRow(seg.rows[userCount] as UiItem)) userCount++;
  const bodyRows = flowRows(seg.rows.slice(userCount), opts);
  // 最新助手正文在派生行流中的落点
  let finalIdx = -1;
  for (let i = seg.rows.length - 1; i >= 0 && finalIdx < 0; i--) {
    const it = seg.rows[i];
    if (it && isAssistantText(it)) finalIdx = bodyRows.findIndex((r) => r.key === it.id);
  }
  const hasFinal = finalIdx >= 0;
  const before = hasFinal ? bodyRows.slice(0, finalIdx) : bodyRows;
  const finalRows: RenderItem[] = hasFinal ? [bodyRows[finalIdx] as RenderItem] : [];
  const after = hasFinal ? bodyRows.slice(finalIdx + 1) : [];
  const expanded = !!opts?.expandedSegs?.has(seg.key);
  // 有最新正文且非运行中才是可折叠形态（参照 collapsible 条件）
  const foldable = hasFinal && !running;
  // 收起态历史区只留错误行（其余折进状态头）
  const visible = (rows: RenderItem[]) => (!foldable || expanded ? rows : rows.filter(isErrorRow));
  const placed: { row: RenderItem; role: SegWrap['role'] }[] = [];
  const place = (rows: RenderItem[], role: SegWrap['role']) => {
    for (const row of rows) placed.push({ row, role });
  };
  place(flowRows(seg.rows.slice(0, userCount), opts), 'user');
  // 运行中不出状态头（参照实现 _An 仅轮次完成后渲染）
  if (!running)
    placed.push({ row: { kind: 'single', item: seg.head, key: seg.key }, role: 'head' });
  place(visible(before), 'history');
  place(finalRows, 'final');
  place(visible(after), 'history');
  // 运行中：流尾工作状态行（参照实现 loading slot——主栏与子面板同形态）
  if (running)
    placed.push({
      row: {
        kind: 'working',
        key: `${seg.key}-working`,
        startedAt: seg.head.startedAt ?? opts?.runningSince,
      },
      role: 'final',
    });
  const collapsible = foldable && (before.length > 0 || after.length > 0);
  let prevWork: boolean | null = null; // null = 轮次首行
  return placed.map(({ row, role }, i) => {
    const work = role !== 'head' && isWorkRow(row);
    const gap: SegWrap['gap'] = prevWork === null ? 'none' : prevWork && work ? 'work' : 'text';
    prevWork = work;
    return {
      ...row,
      wrap: {
        segKey: seg.key,
        role,
        gap,
        last: i === placed.length - 1,
        collapsible: role === 'head' && collapsible,
      },
    };
  });
}

/** 行内活动迹象（流式正文 / 在途工具 / 待答交互）——隐式轮次头的 running 推断。 */
function isActiveRow(it: UiItem): boolean {
  if (it.kind === 'message') return !!it.streaming;
  if (it.kind === 'tool') return it.status === 'running' || it.status === 'held';
  if (it.kind === 'interaction') return it.phase === 'pending';
  return false;
}
function rowTime(it: UiItem): number {
  return it.kind === 'message' && it.timestamp ? Date.parse(it.timestamp) : Number.NaN;
}

/**
 * 无轮次头的流补隐式轮次（对齐参照实现「每个 userInput 即一个轮次单元」）：
 * 子会话事件没有 run 起止行（只有 message/tool_call/tool_result/thinking），
 * 旧会话同理——此前整流落 lead 平铺、没有状态头也没有折叠。处理：按用户输入
 * 行切轮次，在每个用户输入行之前插一枚隐式状态头：
 * - 状态：末轮 running（宿主 lastTurnRunning 注入，缺省按行内活动推断），
 *   其余 done；
 * - 时长：段内首末带时间戳行之差（用户消息 → 末条助手消息）；缺席落 plain
 *  （「已处理」）；running 头带 startedAt（用户消息时刻）供实时计时。
 * 首个用户输入之前的行仍留 lead（平铺）。流里已有显式轮次头则原样返回。
 */
function withImplicitTurnHeads(items: UiItem[], lastTurnRunning?: boolean): UiItem[] {
  if (items.some((it) => it.kind === 'turn_head')) return items;
  const starts: number[] = [];
  items.forEach((it, i) => {
    if (isUserRow(it)) starts.push(i);
  });
  if (starts.length === 0) return items;
  const out: UiItem[] = items.slice(0, starts[0]);
  starts.forEach((start, n) => {
    const rows = items.slice(start, starts[n + 1] ?? items.length);
    const isLast = n === starts.length - 1;
    const running = isLast && (lastTurnRunning ?? rows.some(isActiveRow));
    const times = rows.map(rowTime).filter((t) => Number.isFinite(t));
    const first = times[0];
    const last = times[times.length - 1];
    const span = first !== undefined && last !== undefined ? last - first : Number.NaN;
    out.push({
      kind: 'turn_head',
      id: `th-implicit-${items[start]?.id ?? n}`,
      state: running ? 'running' : 'done',
      ...(running && Number.isFinite(first) ? { startedAt: first } : {}),
      ...(!running && Number.isFinite(span) && span >= 0
        ? { durationMs: span }
        : !running
          ? { state: 'plain' as const }
          : {}),
    });
    out.push(...rows);
  });
  return out;
}

/**
 * 派生渲染流（轮次模型全管线）：
 * 1. 无显式轮次头的流先补隐式轮次（withImplicitTurnHeads）；
 * 2. 轮切段：turn_head 开段、其后行归段直到下一个 turn_head（utils/
 *    turnSegments.splitTurnSegments）；
 * 3. lead 区平铺（无落位信息——宿主按旧行距渲染）；
 * 4. 每段走 segmentRows：用户输入 → 状态头 → 折叠历史 → 最新正文。
 */
export function deriveRenderItems(itemsIn: UiItem[], opts?: DeriveOptions): RenderItem[] {
  const items = withImplicitTurnHeads(itemsIn, opts?.lastTurnRunning);
  const { lead, segs } = splitTurnSegments(items);
  // 两条数据路径的行序归一：回放 = 轮次头在前、用户消息在后（落库时序）；
  // 实时 = 用户消息先落、run_started 后插头 → 用户行落在上一段（或 lead 区）
  // 末尾。把「紧邻下一个轮次头的连续用户输入行」归到该轮段首——两路同形
  //（参照 userInput 行恒在本轮之前）。
  const tailOf = (rows: UiItem[]): UiItem[] => {
    const n = trailingUserCount(rows);
    return n > 0 ? rows.slice(-n) : [];
  };
  const leadTail = segs.length > 0 ? tailOf(lead) : [];
  const out: RenderItem[] = flowRows(lead.slice(0, lead.length - leadTail.length), opts);
  segs.forEach((seg, i) => {
    const ownTail = i < segs.length - 1 ? tailOf(seg.rows) : [];
    const front = i > 0 ? tailOf(segs[i - 1]?.rows ?? []) : leadTail;
    const rows = [...front, ...seg.rows.slice(0, seg.rows.length - ownTail.length)];
    out.push(...segmentRows({ ...seg, rows }, opts));
  });
  // 在途但整流无轮次（无用户输入可切轮）——工作状态行兜底挂流尾
  if (segs.length === 0 && opts?.lastTurnRunning)
    out.push({
      kind: 'working',
      key: 'working-tail',
      startedAt: opts.runningSince,
      // 行距同轮次首末行口径（上沿留白 + 底部收口）——独立成段
      wrap: { segKey: 'working-tail', role: 'final', gap: 'none', last: true, collapsible: false },
    });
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
