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
import type { ArtifactItem, ToolCallItem, TurnHeadItem, UiItem } from '@/state/chat';
import { isBoardDigestOnly } from '@/utils/boardDigest';
import { isProcessOrigin } from '@/utils/attachmentView';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { isNoiseTool, toolImageOf } from '@/utils/toolDisplay';
import {
  isTerminalSubagentStatus,
  launchedSubagentIdOf,
  mergeSubagentPolls,
  subagentToolFamily,
} from '@/utils/subagentRows';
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
  // 轮次产物条（item 282 A-4；设计书 §2.4 line 135）：一个 turn 产出 ≥2 个产物
  // 时，在该 turn 末尾（最终正文之后）聚合展示该 turn 的全部产物——轻量布局
  // 索引（图片缩略图 grid + 非图 compact 卡），数据层沿用既有 ArtifactItem
  //（实时 ArtifactCreated / 回放 ARTIFACT 行同形）。行内产物卡照旧恒显（P1）；
  // 单产物 turn 不生成（避免与行内卡重复）
  | {
      kind: 'turnArtifacts';
      key: string;
      items: ArtifactItem[];
      wrap?: SegWrap;
    }
  // 轮次操作条行（参照 Ykn：轮次容器的末位子项，吃 section 的 gap-5）——
  // 最新助手正文完成后挂在段尾：复制钮 + 时刻，随轮次 hover 显形
  | {
      kind: 'turnActions';
      key: string;
      item: Extract<UiItem, { kind: 'message' }>;
      wrap?: SegWrap;
    }
  // 展开态整体块（用户裁定：展开后应该是一个整体块——状态头（同批来源组/时长）
  //  与折叠历史合成单个内嵌卡片：圆角弱边淡底，来源行在上、细分隔、工作过程在
  //  下，与块外最终正文一眼分区；虚拟化单行承载（高度量测兼容）。仅「已完成且
  //  显式展开且有历史行」生成；收起态错误行恒显在块外）
  | {
      kind: 'turnBlock';
      key: string;
      head: TurnHeadItem;
      rows: RenderItem[];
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
  /** 「显示思考过程」开关（参照 settings.messageStreamShowReasoning / lze）：
   *  false 时每轮只保留第一条思考行，其余滤除；缺省 true 全量显示 */
  showReasoning?: boolean;
  /** 子代理快照状态投影（实例 id → 七态 camelCase 串；MessageList 从 props
   *  .subagents 注入）：D-6 轮次头「子任务运行中」派生态的事实源——段内
   *  start_subagent 卡的派发 id 命中非终态快照时，done 头呈现升级为
   *  awaiting_subagents（父 run 已结束而派发子任务未收口的诚实呈现）。缺席
   *  （未注入——分屏面板等）不派生，done 头原样 */
  subagentStatuses?: Readonly<Record<string, string>>;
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
    // 子代理通知行不进消息流（用户裁定：通知改面板方案——状态/时长/停止由活动
    // 面板的子智能体目录承载；消息流里通知续跑轮只剩「带来源的状态头 + 回答」。
    // 通知行仍是轮次起点与状态头来源标注的依据（withImplicitTurnHeads 在滤除
    // 之前解析），此处仅不渲染）
    if (item.kind === 'message' && item.role === 'user' && parseSubagentNotice(item.text)) continue;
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
/** 轮次的输入行：用户发言 + 子代理通知（通知续跑轮以通知行为输入，排在状态头之前）。 */
function isTurnInputRow(it: UiItem): boolean {
  return it.kind === 'message' && it.role === 'user';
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
/** 用户输入行（消息行且 user 角色）——恒挂 'user' 落位角色：不进 content-col
 *  （宽屏 2/3 列宽），气泡贴内容区右缘（用户裁定）。段中插入的用户行同规
 *  （真机缺陷：挂起轮的用户行曾挂 history 被收窄进 2/3 列、又被折进整体块，
 *  右对齐只到块内缘——「位置乱了」）。与 isSegmentWorkRow 的用户行分支互补。 */
function isUserInputRow(row: RenderItem): boolean {
  return row.kind === 'single' && row.item.kind === 'message' && row.item.role === 'user';
}

/**
 * 恒显行判定（item 282 A-4 = A-1 折叠豁免扩面；owner 拍板采纳设计书 line 105
 * 「全部产物恒显」；item 331 UX 329 P-A 对过程产物例外）：
 * 1. 产物卡行（artifact）——**origin=workspace(3)/framework(4) 的过程产物例外**：
 *    不恒显，收进「已工作」展开区（折叠历史行内可见，下载保留——D-329-6 不裁剪）；
 *    vision(2) 交付物与存量行（origin 缺席/0——D-329-5 兜底）照旧恒显；
 * 2. 带图工具行（screenshot / browser_screenshot 内联 data URL、vision_crop/
 *    redact/annotate 产物 fileId——判定单一出口 toolImageOf）。
 * 非产物工具行（shell/read/head 等）返回 false（仍随工作过程折叠）。导出供测。
 */
export function isAlwaysVisibleRow(row: RenderItem): boolean {
  if (row.kind !== 'single') return false;
  const it = row.item;
  if (it.kind === 'artifact') return !isProcessOrigin(it.origin);
  if (it.kind === 'tool') return toolImageOf(it.tool, it.response) !== null;
  return false;
}

/** 「显示思考过程」关闭时的行滤（参照 k0 + lze）：每轮只留第一条思考行。滤在
 *  摘要组聚合之前——余下的工具行照常成组，不会因抽走思考而断成多组。 */
function keepFirstReasoning(rows: UiItem[]): UiItem[] {
  let seen = false;
  return rows.filter((it) => {
    if (it.kind !== 'reasoning') return true;
    if (seen) return false;
    seen = true;
    return true;
  });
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
/**
 * D-6 轮次头派生升级（纯呈现）：段内 start_subagent 卡（launch 族——段内序，
 * 含归组轮合并后的 bodies）的派发 id 命中非终态快照 → done 头拷贝升级
 * awaiting_subagents；无快照注入 / 全终态 / 非 done 头原样返回（同引用短路）。
 * 判据与设计书 §3-B1 锚定（launchedSubagentIdOf ∩ 快照表非终态）。
 */
function resolveAwaitingHead(seg: TurnSegment, opts: DeriveOptions | undefined): TurnHeadItem {
  if (seg.head.state !== 'done' || !opts?.subagentStatuses) return seg.head;
  const launched = new Set<string>();
  for (const it of seg.rows) {
    if (it.kind === 'tool' && subagentToolFamily(it.tool) === 'launch') {
      const id = launchedSubagentIdOf(it);
      if (id) launched.add(id);
    }
  }
  const pending = [...launched].some(
    (id) => !isTerminalSubagentStatus(opts.subagentStatuses?.[id]),
  );
  return pending ? { ...seg.head, state: 'awaiting_subagents' } : seg.head;
}

function segmentRows(
  seg: TurnSegment,
  opts: DeriveOptions | undefined,
  /** 归组轮的最终正文锚（mergeNoticeBursts 指定）：实质轮的最后一条正文——
   *  否则默认取段内最末一条助手正文（确认语会顶掉主回答） */
  finalItemId?: string,
): RenderItem[] {
  const running = seg.head.state === 'running';
  // D-6 轮次头「子任务运行中」派生（纯呈现——落库/事件面零触碰）：段内
  // start_subagent 卡的派发 id ∩ 非终态快照非空 → done 头升级 awaiting_subagents
  //（running 头不参与——在途父轮本就呈「工作中」）。快照终态后派生自动回落
  // done——无需状态回写，快照 SSE/GET 刷新即收敛
  const head = resolveAwaitingHead(seg, opts);
  let userCount = 0;
  while (userCount < seg.rows.length && isTurnInputRow(seg.rows[userCount] as UiItem)) userCount++;
  // 思考行按「显示思考过程」滤（轮为单位——本轮首条思考恒留）；在途思考行同滤
  const body = seg.rows.slice(userCount);
  const bodyRows = flowRows(opts?.showReasoning === false ? keepFirstReasoning(body) : body);
  // 最新助手正文在派生行流中的落点
  let finalIdx = -1;
  if (finalItemId) finalIdx = bodyRows.findIndex((r) => r.key === finalItemId);
  for (let i = seg.rows.length - 1; i >= 0 && finalIdx < 0; i--) {
    const it = seg.rows[i];
    if (it && isAssistantText(it)) finalIdx = bodyRows.findIndex((r) => r.key === it.id);
  }
  const hasFinal = finalIdx >= 0;
  // 本轮进产物条的产物（任意 mime，行内序；item 331 P-A：origin=workspace(3)/
  // framework(4) 过程产物不进条——owner 点名的 turn 产物条噪声同步消失，过滤后
  // <2 自动不挂条；vision 交付物与存量行照旧）——过程卡本体保留在历史区行内
  //（展开「已工作」可见，下载保留）
  const artifacts: ArtifactItem[] = [];
  for (const r of bodyRows) {
    if (r.kind === 'single' && r.item.kind === 'artifact' && !isProcessOrigin(r.item.origin))
      artifacts.push(r.item);
  }
  const before = hasFinal ? bodyRows.slice(0, finalIdx) : bodyRows;
  const finalRows: RenderItem[] = hasFinal ? [bodyRows[finalIdx] as RenderItem] : [];
  const after = hasFinal ? bodyRows.slice(finalIdx + 1) : [];
  const expanded = !!opts?.expandedSegs?.has(seg.key);
  // 有最新正文且非运行中才是可折叠形态（参照 collapsible 条件）
  const foldable = hasFinal && !running;
  // 收起态历史区只留错误行、用户输入行与恒显行（其余折进状态头）：用户输入
  // 不是工作历史——不随块折叠（真机缺陷：挂起轮的用户消息折进历史后整行消失/
  // 被收窄）；全部产物卡与带图工具行零操作可见（item 282 A-4 → 任意 mime 产物
  // 恒显；带图工具行 A-1 同谓词——完成轮不展开「已工作 N 秒」即见产物卡/缩略图；
  // 非产物工具行仍折叠）。同一谓词作用于 before/after 两区（实时 ArtifactCreated
  // 晚到落在正文之后同样恒显）
  const visible = (rows: RenderItem[]) =>
    !foldable || expanded
      ? rows
      : rows.filter((r) => isErrorRow(r) || isUserInputRow(r) || isAlwaysVisibleRow(r));
  const placed: { row: RenderItem; role: SegWrap['role'] }[] = [];
  const place = (rows: RenderItem[], role: SegWrap['role']) => {
    for (const row of rows) {
      // 用户输入行恒挂 'user' 落位角色：不进 content-col（宽屏 2/3 列宽），
      // 气泡贴内容区右缘——段中插入的用户行同规（用户裁定：用户消息在最右边）
      placed.push({ row, role: isUserInputRow(row) ? 'user' : role });
    }
  };
  place(flowRows(seg.rows.slice(0, userCount)), 'user');
  // 展开态整体块（用户裁定「应该是一个整体块」）：状态头与折叠历史合成单个
  // 内嵌卡片（来源行 + 细分隔 + 工作过程）；收起态错误行恒显、留在块外；非折
  // 叠形态（运行中/无最终正文）全量平铺不进块；运行中不出状态头（参照 _An）。
  // 用户输入行切开整体块（气泡不进块——块内右对齐只到块内缘，须贴内容区右缘）：
  // 块只收首个用户输入行之前的工作行，其后行平铺（用户行/历史行各按各的角色）
  const visibleBefore = visible(before);
  const cut = visibleBefore.findIndex(isUserInputRow);
  const blockRows = cut === -1 ? visibleBefore : visibleBefore.slice(0, cut);
  const tailBefore = cut === -1 ? [] : visibleBefore.slice(cut);
  if (foldable && expanded && blockRows.length > 0) {
    placed.push({
      // 键与收起态头行键区分（:open 后缀）：展开/收起换行重挂，行高量测不重套旧值
      row: { kind: 'turnBlock', key: `${seg.key}:open`, head, rows: blockRows },
      role: 'head',
    });
  } else {
    if (!running) placed.push({ row: { kind: 'single', item: head, key: seg.key }, role: 'head' });
    place(blockRows, 'history');
  }
  place(tailBefore, 'history');
  place(finalRows, 'final');
  place(visible(after), 'history');
  // 轮次产物条（item 282 A-4；设计书 line 135）：本轮产出 ≥2 个产物时在轮次
  // 末尾（最终正文与正文后恒显行之后、操作条之前）挂一条聚合产物条；单产物
  // 不挂（行内产物卡已恒显，避免重复）。产物来源 = 段内交付面 artifact 行
  //（任意 mime、before/after 两区同收——实时 ArtifactCreated 晚到落 after 区也
  // 计入；过程产物已在上游收集面滤除——item 331 P-A）
  if (artifacts.length >= 2)
    placed.push({
      row: { kind: 'turnArtifacts', key: `${seg.key}:artifacts`, items: artifacts },
      role: 'final',
    });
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
  // 工作状态行 / 操作条 / 产物条不是内容行，跳过取其前最后一行
  if (running) {
    for (let i = placed.length - 1; i >= 0; i--) {
      const p = placed[i];
      const row = p?.row;
      if (
        !p ||
        !row ||
        row.kind === 'working' ||
        row.kind === 'turnActions' ||
        row.kind === 'turnArtifacts'
      )
        continue;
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
 * 派生轮次头（对齐参照实现「每个输入即一个轮次单元」）：
 * - 无显式轮次头的流：子会话事件没有 run 起止行（只有 message/tool_call/
 *   tool_result/thinking），旧会话同理——此前整流落 lead 平铺、没有状态头也没有
 *   折叠。按用户输入行切轮次，在每个用户输入行之前插一枚隐式状态头；
 * - 通知续跑（两种流都适用）：子代理通知行触发的续跑同样自成一轮（参照
 *   backgroundResult 来源轮——后台结果作为新一轮的输入）。通知续跑没有 run 起止
 *   行，回放里会并进上一轮：对最后一条通知的回复成了那一轮的最终正文，真正的
 *   主回答被折进历史（用户实测：调研总结藏在折叠里，末尾留一条「这是 xxx 的
 *   完成通知」）。通知行之前已有本轮内容时插隐式头——通知行成为新一轮的输入行，
 *   其后的回复是该轮的最终正文；紧跟轮次头 / 输入行（本轮尚无内容）的通知不切，
 *   连续通知不会切出只有输入的空轮。
 * 状态：末轮 running（宿主 lastTurnRunning 注入，缺省按行内活动推断），其余 done；
 * 时长：段内首末带时间戳行之差（输入行 → 末条助手消息）；缺席落 plain
 * （「已处理」）；running 头带 startedAt（输入行时刻）供实时计时。
 * 首个轮次起点之前的行仍留 lead（平铺）。
 */
function withImplicitTurnHeads(items: UiItem[], lastTurnRunning?: boolean): UiItem[] {
  const hasExplicit = items.some((it) => it.kind === 'turn_head');
  // 轮次起点扫描：用户输入行（仅无显式头的流）/ 已有内容之后的通知行。hasBody 初值
  // true——流首的通知行之前没有轮次可并，同样自成起点。三类通知不切：紧跟轮次头 /
  // 输入行（本轮尚无内容）；流尾（其后还没有任何行——续跑回复未落库，留在上一轮
  // 历史里，回复到达后重算即自成一轮）；其后紧接显式轮次头（归下一轮）
  const starts: number[] = [];
  let hasBody = true;
  items.forEach((it, i) => {
    if (it.kind === 'turn_head') hasBody = false;
    else if (it.kind === 'message' && it.role === 'user') {
      if (
        isUserRow(it)
          ? !hasExplicit
          : hasBody && i < items.length - 1 && items[i + 1]?.kind !== 'turn_head'
      ) {
        starts.push(i);
      }
      hasBody = false;
    } else hasBody = true;
  });
  if (starts.length === 0) return items;
  const out = items.slice(0, starts[0]);
  starts.forEach((start, n) => {
    // 段末 = 下一个起点，或其间首个显式轮次头（通知续跑轮之后新 run 的头）
    let end = starts[n + 1] ?? items.length;
    for (let j = start + 1; j < end; j++) {
      if (items[j]?.kind === 'turn_head') {
        end = j;
        break;
      }
    }
    const rows = items.slice(start, end);
    // 末轮：其后既无别的起点、也无显式轮次头
    const isLast = end === items.length;
    const running = isLast && (lastTurnRunning ?? rows.some(isActiveRow));
    const times = rows.map(rowTime).filter((t) => Number.isFinite(t));
    const first = times[0];
    const last = times[times.length - 1];
    const span = first !== undefined && last !== undefined ? last - first : Number.NaN;
    // 来源标注：起点行是子代理通知行 → 状态头承载「✓ 名称 · 已工作 N 秒」（通知
    // 条目行本身由 flowRows 滤除不进消息流——来源/状态变化在活动面板承载）
    const startNotice = parseSubagentNotice(
      items[start]?.kind === 'message' ? items[start].text : undefined,
    );
    out.push({
      kind: 'turn_head',
      id: `th-implicit-${items[start]?.id ?? n}`,
      state: running ? 'running' : 'done',
      ...(startNotice ? { source: { name: startNotice.name, status: startNotice.status } } : {}),
      ...(running && Number.isFinite(first) ? { startedAt: first } : {}),
      ...(!running && Number.isFinite(span) && span >= 0
        ? { durationMs: span }
        : !running
          ? { state: 'plain' as const }
          : {}),
    });
    out.push(...rows);
    // 段末被显式轮次头截断时，截断点到下一段起点之间的显式轮（头 + 其后行）
    // 原样拼回——否则通知轮之后的所有显式轮整段丢失（真机：审批卡所在的轮
    // 整轮不渲染，页面只剩前两轮）
    const next = starts[n + 1] ?? items.length;
    if (end < next) out.push(...items.slice(end, next));
  });
  return out;
}

/**
 * 同批通知轮展示归组（用户裁定：同批完成的子代理先成组排开、主回答收尾在后
 * ——后端按会话串行投递通知，总结先于晚到的通知落库 27ms~数秒，逐轮平铺读作
 * 「一个子代理 → 主回答 → 另两个子代理」）。连续的通知轮（段头带来源标注）
 * 合并为一轮展示：来源纵向堆叠（各带状态/时长），**实质轮**（有工具/交互等
 * 工作行或多段正文）的工作行与最终正文保留——点开状态头只展开真实工作过程；
 * **纯确认轮**（思考 + 单条确认语——通知续跑的典型确认形态）的正文不进归组
 * 轮：展开铺出一堆「完成通知，无需处理」是用户实测的「更乱」根因（来源行已
 * 承载它们的身份，报告全文从子面板可达）。整批皆确认轮时保留最末一条兜底。
 * 单轮不成组（原样）。
 */
function mergeNoticeBursts(segs: TurnSegment[]): { seg: TurnSegment; finalItemId?: string }[] {
  const out: { seg: TurnSegment; finalItemId?: string }[] = [];
  let i = 0;
  while (i < segs.length) {
    const seg = segs[i] as TurnSegment;
    if (!seg.head.source) {
      out.push({ seg });
      i += 1;
      continue;
    }
    let j = i + 1;
    while (j < segs.length && (segs[j] as TurnSegment).head.source) j += 1;
    const run = segs.slice(i, j) as TurnSegment[];
    if (run.length === 1) {
      out.push({ seg });
      i = j;
      continue;
    }
    const sources = run.map((s) => ({
      name: s.head.source?.name ?? '',
      status: s.head.source?.status ?? '',
      state: s.head.state,
      ...(s.head.durationMs !== undefined ? { durationMs: s.head.durationMs } : {}),
    }));
    const bodies: UiItem[] = [];
    const acks: UiItem[] = [];
    let finalItemId: string | undefined;
    for (const s of run) {
      // 剥掉通知输入行（来源已由 sources 承载；渲染层亦整行滤除）
      let inputCount = 0;
      while (inputCount < s.rows.length && isTurnInputRow(s.rows[inputCount] as UiItem))
        inputCount += 1;
      const body = s.rows.slice(inputCount);
      const texts = body.filter(isAssistantText);
      // 实质轮 = 有工作行（工具/交互/产物/分隔条）或多段正文的轮；纯确认轮 =
      // 思考 + 单条正文（实质轮必有工具工作行）
      const substantive =
        texts.length > 1 ||
        body.some(
          (b) =>
            b.kind === 'tool' ||
            b.kind === 'interaction' ||
            b.kind === 'artifact' ||
            b.kind === 'divider',
        );
      if (substantive) {
        bodies.push(...body);
        const last = texts[texts.length - 1];
        if (last) finalItemId = last.id;
      } else {
        acks.push(...body);
      }
    }
    // 整批皆确认（无实质轮）→ 保留最末确认轮兜底可见，批次不至于空转
    const rows = finalItemId ? bodies : [...bodies, ...acks];
    if (!finalItemId) {
      const texts = rows.filter(isAssistantText);
      finalItemId = texts[texts.length - 1]?.id;
    }
    const first = run[0] as TurnSegment;
    const { source: _dropSource, ...headRest } = first.head;
    void _dropSource;
    out.push({
      seg: { key: first.key, head: { ...headRest, sources }, rows },
      ...(finalItemId ? { finalItemId } : {}),
    });
    i = j;
  }
  return out;
}

/**
 * 派生渲染流（轮次模型全管线）：
 * 1. 无显式轮次头的流先补隐式轮次（withImplicitTurnHeads）；
 * 2. 轮切段：turn_head 开段、其后行归段直到下一个 turn_head（utils/
 *    turnSegments.splitTurnSegments）；
 * 3. lead 区平铺（无落位信息——宿主按旧行距渲染）；
 * 4. 每段走 segmentRows：用户输入 → 状态头 → 折叠历史 → 最新正文；
 * 5. 连续通知轮展示归组（mergeNoticeBursts）：同批子代理来源成组、主回答收尾。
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
  const adjusted = segs.map((seg, i) => {
    const ownTail = i < segs.length - 1 ? tailOf(seg.rows) : [];
    const front = i > 0 ? tailOf(segs[i - 1]?.rows ?? []) : leadTail;
    return { ...seg, rows: [...front, ...seg.rows.slice(0, seg.rows.length - ownTail.length)] };
  });
  for (const { seg, finalItemId } of mergeNoticeBursts(adjusted)) {
    out.push(...segmentRows(seg, opts, finalItemId));
  }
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
