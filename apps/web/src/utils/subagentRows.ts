// 父子通信行展示语义纯函数（对齐参照实现 Ggn 子智能体行 / k0·Rhn 状态行并入
// / 会话族工具行）：工具族识别、实例 id 提取、状态轮询并入启动行、展示名与
// 颜色、子代理实时动作文案。全部纯函数——chatFlow 派生与 AgentRow / ToolCard
// 渲染共用。
import { createContext } from 'react';
import type { SubagentSnapshot } from '@/api/types';
import type { ToolCallItem, UiItem } from '@/state/chat';
import { parseToolArgs, toolKindLabel } from '@/utils/toolDisplay';

/**
 * 子代理通信工具族（crates/builtin-tools 注册名）：
 * start_subagent=启动子代理 / subagent_status=查询某子代理状态 /
 * message_subagent=向已有子代理发消息。
 */
export type SubagentToolFamily = 'launch' | 'status' | 'message';

const SUBAGENT_FAMILY: Record<string, SubagentToolFamily> = {
  start_subagent: 'launch',
  subagent_status: 'status',
  message_subagent: 'message',
};

/** 工具是否子代理通信族（基础名判定——剥回放派生标签 "shell · cmd" 形态）。 */
export function subagentToolFamily(tool: string): SubagentToolFamily | null {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  return SUBAGENT_FAMILY[base] ?? null;
}

function idOf(v: unknown): string | null {
  return typeof v === 'string' && v.trim() ? v.trim() : null;
}

/** 启动行的子代理实例 id：start_subagent 回执 response.id（原生字段）。 */
export function launchedSubagentIdOf(item: Pick<ToolCallItem, 'response'>): string | null {
  return idOf(parseToolArgs(item.response)?.['id']);
}

/** 通信行（查状态 / 发消息）的目标子代理 id：args.id 优先，回执 response.id 兜底。 */
export function targetSubagentIdOf(item: Pick<ToolCallItem, 'args' | 'response'>): string | null {
  return idOf(parseToolArgs(item.args)?.['id']) ?? idOf(parseToolArgs(item.response)?.['id']);
}

export interface SubagentMerge {
  /** 轮询卡摘除后的行序列（无并入时原样拷贝） */
  rows: UiItem[];
  /** 启动行 id → 并入的状态轮询卡（时序） */
  polls: Map<string, ToolCallItem[]>;
}

/**
 * 状态轮询并入启动行（参照 k0/Rhn：子智能体状态行不单独成行，并入其 agent
 * 工具调用行）：同一行序列（轮次段）内，subagent_status 卡并入其前的同一子代理
 * 实例的 start_subagent 行——启动行承载该子代理在本轮内的最新状态。
 * 段外的轮询（对早前轮次启动的子代理）无启动行可并，照常留主流成会话族
 * 工具行。在途轮询（实时 tool_call_started 不带参数、尚无回执）目标未知：本段
 * 只有一个启动行时目标无歧义 → 并入（否则在途期会短暂单独成卡、回执到达又
 * 消失）；多个启动行时不并，回执到达后派生重算即并。
 */
export function mergeSubagentPolls(rows: readonly UiItem[]): SubagentMerge {
  const launches = new Map<string, ToolCallItem>();
  let soleLaunch: ToolCallItem | undefined;
  let launchCount = 0;
  for (const it of rows) {
    if (it.kind !== 'tool' || subagentToolFamily(it.tool) !== 'launch') continue;
    launchCount += 1;
    soleLaunch = it;
    const id = launchedSubagentIdOf(it);
    if (id) launches.set(id, it);
  }
  if (launchCount !== 1) soleLaunch = undefined;
  const polls = new Map<string, ToolCallItem[]>();
  const hidden = new Set<string>();
  for (const it of rows) {
    if (it.kind !== 'tool' || subagentToolFamily(it.tool) !== 'status') continue;
    const id = targetSubagentIdOf(it);
    const launch = id ? launches.get(id) : soleLaunch;
    if (!launch) continue;
    hidden.add(it.id);
    const list = polls.get(launch.id);
    if (list) list.push(it);
    else polls.set(launch.id, [it]);
  }
  return {
    rows: hidden.size ? rows.filter((r) => !hidden.has(r.id)) : [...rows],
    polls,
  };
}

/** 子代理实例 id → 显示名投影（MessageList 提供、ToolCard 会话族行消费——
 *  message_subagent 回执无 name 只有 id，快照名是唯一可读名）。 */
export const SubagentNamesContext = createContext<Readonly<Record<string, string>>>({});

/** 子代理名 → 展示名：快照名表优先，缺席回落原名。 */
export function subagentDisplayName(
  id: string | null,
  names: Readonly<Record<string, string>>,
): string {
  const n = id ? names[id] : undefined;
  return n || id || '子智能体';
}

/** 参照实现子代理调色板（yG）。 */
const AGENT_PALETTE = [
  '#54B9A6',
  '#F19D38',
  '#6464EF',
  '#885CF5',
  '#3C82F6',
  '#ED712E',
  '#EB4699',
  '#5BC67A',
  '#EA4045',
] as const;

/** 子代理颜色（参照 G$t：名逐字符 31 进制哈希 mod 360，再取调色板）。 */
export function agentColorOf(name: string): string {
  let h = 0;
  for (const ch of name) h = (h * 31 + (ch.codePointAt(0) ?? 0)) % 360;
  return AGENT_PALETTE[h % AGENT_PALETTE.length] ?? AGENT_PALETTE[0];
}

/** 任务标题：首个非空行、空白折叠（长任务多行——行只取一行标题）。 */
export function taskTitleOf(task: string | null | undefined): string {
  const first = (task ?? '')
    .split('\n')
    .map((l) => l.trim())
    .find((l) => l.length > 0);
  return (first ?? '').replace(/\s+/g, ' ');
}

/** 子代理实时动作文案：快照 currentTool（"工具名: 参数摘要"）→ 「正在读取 a.md」。 */
export function childActivityText(currentTool: string | null | undefined): string | null {
  const raw = (currentTool ?? '').trim();
  if (!raw) return null;
  const m = /^([A-Za-z0-9_]+)\s*:\s*([\s\S]*)$/.exec(raw);
  const tool = m?.[1] ?? raw;
  const detail = (m?.[2] ?? '').trim();
  const label = toolKindLabel(tool, true);
  return detail ? `${label} ${detail}` : label;
}

/** 子代理是否在途（queued/running——启动行呈实时动作 / 等待态的判定）。 */
export function isChildActive(status: string | null | undefined): boolean {
  return status === 'queued' || status === 'running';
}

/**
 * 子代理快照七态的终态判定（R2-I2；item 337 起单源迁至本模块——派生层
 * （chatFlow D-6 轮次头）、hooks、渲染层共用；api/hooks 同名再导出保持既有
 * import 面兼容）：completed/failed/cancelled 终态；queued/running/
 * waitingForHuman/parked 活跃（在途轮可能真实存在——悬挂 running 头是活动
 * 而非悬挂态）。null/未知值（快照缺席——刷新态回读未完成，或快照 map 无对应
 * 条目）按终态口径处理（Q4 原行为保持：收尾消灭假活动；快照回读完成后状态
 * 由消费侧派生响应）。
 */
export function isTerminalSubagentStatus(status: string | null | undefined): boolean {
  return (
    status !== 'queued' &&
    status !== 'running' &&
    status !== 'waitingForHuman' &&
    status !== 'parked'
  );
}

/**
 * 启动行的状态标签（参照 Ggn showStatusLabel：running / done 不出标签，其余
 * 状态出标签）：排队中「等待中」、失败「执行失败」、取消「已停止」、需人处理
 * 「需要处理」、停靠「空闲」；运行中 / 已完成 → null。
 */
export function childStatusLabel(status: string | null | undefined): string | null {
  switch (status) {
    case 'queued':
      return '等待中';
    case 'failed':
      return '执行失败';
    case 'cancelled':
      return '已停止';
    case 'waitingForHuman':
      return '需要处理';
    case 'parked':
      return '空闲';
    default:
      return null;
  }
}

/** 会话族行的子代理状态文案（查状态回执 status → 中文——参照 session 状态词表）。 */
export function childStateText(status: string | null | undefined): string | null {
  switch (status) {
    case 'queued':
      return '已排队';
    case 'running':
      return '运行中';
    case 'completed':
      return '已完成';
    case 'cancelled':
      return '已停止';
    case 'failed':
      return '执行失败';
    case 'waitingForHuman':
      return '需要处理';
    case 'parked':
      return '空闲';
    default:
      return null;
  }
}

/** 快照是否在途且带实时动作（启动行主文本切到实时动作的判定）。 */
export function childLiveAction(snap: SubagentSnapshot | undefined): string | null {
  if (!snap || !isChildActive(snap.status)) return null;
  return childActivityText(snap.currentTool);
}

/** 回执里的子代理状态（subagent_status / start_subagent 的 response.status）。 */
export function responseStatusOf(item: Pick<ToolCallItem, 'response'>): string | null {
  const s = parseToolArgs(item.response)?.['status'];
  return typeof s === 'string' && s.trim() ? s.trim() : null;
}

/** 回执里的子代理名（subagent_status / start_subagent 的 response.name）。 */
export function responseNameOf(item: Pick<ToolCallItem, 'response'>): string | null {
  const n = parseToolArgs(item.response)?.['name'];
  return typeof n === 'string' && n.trim() ? n.trim() : null;
}
