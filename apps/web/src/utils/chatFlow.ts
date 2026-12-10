// 会话流渲染编排纯函数（轮次模型 + 分组派生）——对齐参照实现 v4 会话时间线
// 轮次单元（TAn section / yAn 段）：一个轮次 = 用户输入行在前 → 状态头
// 「已工作 N 秒 ›」→ 折叠历史 → 最新助手正文（恒显）。完成的轮次把中间过程
// （思考行/摘要组/工具卡/子智能体行/交互卡/中间正文）折进状态头后面，只留
// 最终回复；运行中的轮次与无最终正文的轮次默认全量展开（参照
// assistantHistoryDefaultOpen 判定：末轮在途 / 单段无最新正文且有工作行 →
// 默认展开，状态头不出折叠箭头）。
// 分段/分组在虚拟化之前派生——派生后的数组直接喂 virtualizer（measureElement
// 动态测高支持组展开变高）。回放与流式两路 UiItem 经同一函数——同形铁律的
// 落地点（切段纯函数在 utils/turnSegments）。
import type { ToolCallItem, UiItem } from '@/state/chat';
import { isBoardDigestOnly } from '@/utils/boardDigest';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { isNoiseTool } from '@/utils/toolDisplay';
import { mergeSubagentPolls, subagentToolFamily } from '@/utils/subagentRows';
import { isGroupableRow, type GroupItem } from '@/utils/summaryGroup';
import { splitTurnSegments, type TurnSegment } from '@/utils/turnSegments';

/** 段内行落位（参照 yAn 段内序）。虚拟化逐行渲染下每行自带落位信息——宿主
 * 按 gap/last 施加行距（参照 section gap-5 / pt-14 / pb-5）。 */
export interface SegWrap {
  segKey: string;
  /** user=段首用户输入（状态头之前）/ head=状态头 / history=折叠历史 /
   *  final=最新助手正文及其后的恒显行 */
  role: 'user' | 'head' | 'history' | 'final';
  /** 与上一行的行距（参照实现盒模型，真机参考帧逐像素校准）：text=段内兄弟
   *  行距 20px（section flex-col gap-5 / 段内区兄弟 mt-5）；work=相邻工作行
   *  16px（[data-conversation-work-items] 的 flex gap-1 + `>*+*` padding-top
   *  12px）；slot=流尾工作状态行 12px（段内区 loading slot 的 mt-3）；none=轮次
   *  首行（宿主施加 section 的 pt-14） */
  gap: 'none' | 'text' | 'work' | 'slot';
  /** 轮次末行（参照 section pb-5 收口） */
  last: boolean;
  /** 状态头可折叠：存在可由用户开合的历史行时为 true（出折叠箭头、可点）；
   *  无历史/运行中/历史含错误行（默认展开）为 false（参照 _An 的 collapsible
   *  条件——onOpenChange 缺席的头不可点、不出箭头） */
  collapsible: boolean;
}

export type RenderItem =
  | { kind: 'single'; item: UiItem; key: string; wrap?: SegWrap }
  // 摘要组（参照 uAn/l2e）：相邻的思考行与可归类工具行（≥2）折成一行，点开
  // 逐行展开。live=运行中轮次的尾部组（参照 m：taskRunning && tailRowId===
  // lastRowId）——收起态组头改显当前活动行的完整摘要并随活动项切换滚动
  | { kind: 'toolGroup'; items: GroupItem[]; key: string; wrap?: SegWrap; live?: boolean }
  // 子智能体启动行（参照 Ggn agentToolCall）：独立行不入摘要组；polls=本段内
  // 并入的状态轮询卡（参照 k0/Rhn——状态行不单独成行）
  | {
      kind: 'agent';
      item: ToolCallItem;
      polls: ToolCallItem[];
      key: string;
      wrap?: SegWrap;
    }
  // 运行中轮次的流尾工作状态行「工作中 N 秒」（参照实现 loading slot 行）——
  // 运行中不出状态头（状态头仅完成后渲染），在途时长由本行承载
  | { kind: 'working'; key: string; startedAt?: number; wrap?: SegWrap }
  // 轮次操作条行（参照 Ykn：轮次容器的末位子项，吃 section 的 gap-5）——
  // 最新助手正文完成后挂在段尾：复制钮 + 时刻，随轮次 hover 显形
  | {
      kind: 'turnActions';
      key: string;
      item: Extract<UiItem, { kind: 'message' }>;
      wrap?: SegWrap;
    };

/** 派生选项（历史展开态段 key 集合由 MessageList 模块级 Map 派生——点击状态头
 *  写回）。 */
export interface DeriveOptions {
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
 * 单一渲染流管线（lead 区与段内共用）：噪声过滤 → 状态轮询并入启动行 →
 * 相邻折叠组。子智能体启动行先行摘出为独立行（参照 agentToolCall 不进摘要组，
 * 且打断相邻分组——其后工具行另起一组）。
 */
function flowRows(rows: UiItem[]): RenderItem[] {
  const out: RenderItem[] = [];
  // 噪声过滤先行（组不吞噪声——内部工具对用户零信息量）。纯留言板摘要的用户行
  // 同滤（系统给模型的引导行，本轮无用户发言——不出气泡也不留空白行；轮切段
  // 仍以它为界，只是不渲染）
  const visible: UiItem[] = [];
  for (const item of rows) {
    if (item.kind === 'tool' && isNoiseTool(item.tool)) continue;
    if (item.kind === 'message' && item.role === 'user' && isBoardDigestOnly(item.text)) continue;
    visible.push(item);
  }
  const merged = mergeSubagentPolls(visible);
  let buf: GroupItem[] = [];
  let bufKey = '';
  const flush = () => {
    if (!buf.length) return;
    if (buf.length === 1) out.push({ kind: 'single', item: buf[0] as UiItem, key: bufKey });
    else out.push({ kind: 'toolGroup', items: buf.slice(), key: bufKey });
    buf = [];
    bufKey = '';
  };
  for (const item of merged.rows) {
    if (item.kind === 'tool' && subagentToolFamily(item.tool) === 'launch') {
      flush();
      out.push({
        kind: 'agent',
        item,
        polls: merged.polls.get(item.id) ?? [],
        key: item.id,
      });
      continue;
    }
    if (item.kind === 'reasoning' || (item.kind === 'tool' && isGroupableRow(item))) {
      if (!buf.length) bufKey = item.id;
      buf.push(item);
      continue;
    }
    flush();
    out.push({ kind: 'single', item, key: item.id });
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
/** 轮次内的工作行（参照 work item）：历史区的全部行——工具卡 / 折叠组 /
 *  链胶囊 / 交互卡 / 错误行 / **中间正文**都是 work item（相邻 16px、不挂操作
 *  条）；段中再插入的用户输入行按用户行距排。 */
function isSegmentWorkRow(row: RenderItem): boolean {
  if (row.kind !== 'single') return true;
  return row.item.kind === 'message' ? row.item.role !== 'user' : true;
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
  const bodyRows = flowRows(seg.rows.slice(userCount));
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
  place(flowRows(seg.rows.slice(0, userCount)), 'user');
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
  // 轮次操作条（参照 Ykn 是轮次容器的末位子项）：轮次完成后，最新助手正文是
  // 完成态才挂段尾。运行中不挂（参照 ee && w：在途轮次 w 恒为 undefined——
  // 此前运行中也挂一条不可见的操作条占位，流尾「工作中」行被顶离正文）
  const finalRow: RenderItem | undefined = hasFinal ? bodyRows[finalIdx] : undefined;
  if (
    !running &&
    finalRow?.kind === 'single' &&
    finalRow.item.kind === 'message' &&
    finalRow.item.role === 'assistant' &&
    !finalRow.item.streaming &&
    finalRow.item.text
  ) {
    placed.push({
      row: { kind: 'turnActions', key: `${seg.key}:actions`, item: finalRow.item },
      role: 'final',
    });
  }
  // 运行中轮次的尾部摘要组（参照 m：taskRunning && tailRowId === lastRowId）——
  // 其收起态组头改显当前活动行的完整摘要并随活动项切换滚动（"轮播"推进感）；
  // 工作状态行 / 操作条不是内容行，跳过取其前最后一行
  if (running) {
    for (let i = placed.length - 1; i >= 0; i--) {
      const p = placed[i];
      const row = p?.row;
      if (!p || !row || row.kind === 'working' || row.kind === 'turnActions') continue;
      if (row.kind === 'toolGroup') p.row = { ...row, live: true };
      break;
    }
  }
  let prevWork: boolean | null = null; // null = 轮次首行
  return placed.map(({ row, role }, i) => {
    // 工作行 = 历史区里的行（参照实现：历史区与最新正文之后的行都是 work
    // item）；用户行 / 状态头 / 最新正文不是。流尾工作状态行是 loading slot
    //（恒 12px，不参与相邻工作行判定）
    const slot = row.kind === 'working';
    const work = role === 'history' && !slot && isSegmentWorkRow(row);
    const gap: SegWrap['gap'] = slot
      ? 'slot'
      : prevWork === null
        ? 'none'
        : prevWork && work
          ? 'work'
          : 'text';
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

/** 行内活动迹象（流式正文 / 在途思考 / 在途工具 / 待答交互）——隐式轮次头的
 *  running 推断。 */
function isActiveRow(it: UiItem): boolean {
  if (it.kind === 'message') return !!it.streaming;
  if (it.kind === 'reasoning') return !!it.streaming;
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
  const out: RenderItem[] = flowRows(lead.slice(0, lead.length - leadTail.length));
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

/** 流尾「工作中」实时时长（对齐参照实现 W1t）：秒位恒出——时、分（有时或分才
 *  出）之后秒总带："2 分 1 秒"、"48 时 27 分 33 秒"（实时计时行每秒都在走；状态头
 *  的 formatWorkDuration 只留高位两段）。不足 1 秒计 "1 秒"。 */
export function formatLiveElapsed(ms: number): string {
  if (!Number.isFinite(ms) || ms < 1000) return '1 秒';
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const parts: string[] = [];
  if (h > 0) parts.push(`${h} 时`);
  if (h > 0 || m > 0) parts.push(`${m} 分`);
  parts.push(`${s} 秒`);
  return parts.join(' ');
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
