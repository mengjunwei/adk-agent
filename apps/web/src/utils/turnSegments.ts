// 轮次段切分与父子交互链聚合纯函数（轮次段聚合呈现批——根治父子多轮交互
// message_subagent 卡 → 正文 → subagent_status 卡 → … 每轮平铺的割裂感）。
//
// 参照机制（ZCode 逆向实证——gvt 轮次分段函数，仓库内禁提参照实现项目名）：
// 每段 = 触发行 + 该轮全部后续行聚合呈现；段头元信息（状态/时长）。
// 我方落地形态：turn_head（Z3 已有）升级为段的开启标记——其后所有行归入段
// 容器直到下一个 turn_head。切段在渲染派生层（chatFlow.deriveRenderItems）
// 做，回放（replayToItems）与流式（applySseEvent）两路 UiItem 经同一派生函数
// ——同形天然成立，状态机零改动（纯前端数据结构重组）。
import type { ToolCallItem, TurnHeadItem, UiItem } from '@/state/chat';
import { parseToolArgs } from '@/utils/toolDisplay';

// ── 子代理交互工具族（父子轮询链聚合对象）──
// crates/builtin-tools 注册面：message_subagent（父→子发消息）/ subagent_status
// （子代理状态轮询）。两族是同一交互会话的两类动作（真机 01a2589e…9a8e 会话
// ordinal 125/132/139 链实证：message → status → status 交替轮询），统一聚合
// 为一枚胶囊链。start_subagent 不入族：它是发起（一次性），args 无对象 id 锚
// （{task,name,...}）——保守不聚。
const SUBAGENT_EXCHANGE_TOOLS = new Set(['message_subagent', 'subagent_status']);

/** 是否子代理交互族工具卡（基础名判定——剥回放派生标签 "shell · cmd" 形态）。 */
export function isSubagentExchangeTool(tool: string): boolean {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  return SUBAGENT_EXCHANGE_TOOLS.has(base);
}

/** 工具卡的最小可聚合形态（ToolCallItem 结构子集——派生层不依赖完整 UiItem）。 */
export interface ExchangeCardLike {
  id: string;
  callId: string;
  tool: string;
  status: ToolCallItem['status'];
  args?: string;
  response?: unknown;
}

/**
 * 交互卡的子代理对象 id（链聚合锚——"同 callId 对象"的落地口径）：
 * args.id（message_subagent / subagent_status 参数对象里的实例 id）优先，
 * response.id 兜底（args 缺席的孤儿卡——真机 result 行 response 恒带 id）。
 *
 * 裁量论证：SSE callId 每轮调用皆新（真机链 call_0d17/call_f9c3/call_af63
 * 三连各不相同），按 callId 聚合永远单卡、与"重复轮询卡折叠"的意图矛盾；
 * 子代理实例 id 才是同一对象的轮询交互链的稳定锚。无 id 的族内卡不聚（保守
 * ——解析失败的卡留在主流平铺，信息不丢）。
 */
export function subagentObjectIdOf(card: Pick<ExchangeCardLike, 'args' | 'response'>): string | null {
  const a = parseToolArgs(card.args);
  const id = a?.['id'];
  if (typeof id === 'string' && id.trim()) return id.trim();
  const r = parseToolArgs(card.response);
  const rid = r?.['id'];
  return typeof rid === 'string' && rid.trim() ? rid.trim() : null;
}

/**
 * 链的显示名派生（胶囊文案"与子代理 {name} 交互 · N 次"的名字段）：
 * ① 链内任一卡 response.name（subagent_status 回执原生命名字段——真机
 *    response {agent,id,mode,name,status}）；② 快照名表（state.subagents
 *    id→name 投影，ChatPage 注入）；③ null（文案回落"与子代理交互"——名字
 *    未知不硬造，id 前 8 位对用户零信息量不展示）。
 */
export function subagentExchangeName(
  cards: ReadonlyArray<Pick<ExchangeCardLike, 'args' | 'response'>>,
  names?: Record<string, string>,
): string | null {
  for (const card of cards) {
    const r = parseToolArgs(card.response);
    const n = r?.['name'];
    if (typeof n === 'string' && n.trim()) return n.trim();
  }
  if (names) {
    for (const card of cards) {
      const id = subagentObjectIdOf(card);
      const n = id ? names[id] : undefined;
      if (n) return n;
    }
  }
  return null;
}

// ── 轮次段切分 ──

/** 一个轮次段：段头 + 段内行（不含头）。key=段头 id（渲染行键稳定锚）。 */
export interface TurnSegment {
  key: string;
  head: TurnHeadItem;
  rows: UiItem[];
}

/** 切分结果：首段头之前的游离行 + 段序列。 */
export interface TurnSplit {
  lead: UiItem[];
  segs: TurnSegment[];
}

/**
 * turn_head 升级为轮次段开启标记（对齐参照 gvt 分段）：扫描 UiItem 流，
 * turn_head 开段、其后所有行（工具卡/正文/交互卡/分隔条/错误行）归入该段
 * 直到下一个 turn_head——run_finished 不关段（段延伸：子代理通知行/收尾
 * 验证卡在上一段容器尾部，真机 parent-events ordinal 23-28 实证它们语义
 * 属于上一轮）。无 turn_head 的旧会话/流式段前区全部落 lead（零破坏——
 * 平铺形态原样）。段头必收 lead 后首个 turn_head（头只开在流末或上段闭合后）。
 */
export function splitTurnSegments(items: UiItem[]): TurnSplit {
  const lead: UiItem[] = [];
  const segs: TurnSegment[] = [];
  let cur: TurnSegment | null = null;
  for (const it of items) {
    if (it.kind === 'turn_head') {
      cur = { key: it.id, head: it, rows: [] };
      segs.push(cur);
      continue;
    }
    if (cur) cur.rows.push(it);
    else lead.push(it);
  }
  return { lead, segs };
}

// ── 父子交互链聚合（段内特化）──

/** 聚合产物：一枚胶囊链（同对象 id 的族内卡序列——锚在链首卡位置）。 */
export interface ExchangeGroup {
  /** 显示名（response.name / 快照名表派生；null 文案回落） */
  name: string | null;
  /** 链内全部卡（点击展开逐卡 ToolCard——重复轮询卡不逐张平铺） */
  cards: ExchangeCardLike[];
  /** 链中任一卡 running（胶囊运行态小点/旋转指示） */
  running: boolean;
}

/** 链锚映射：行下标 → 该行起的链（deriveRenderItems 装配消费）。 */
export type ExchangeAnchors = Map<number, ExchangeGroup>;

/**
 * 段内连续族内卡聚合扫描（正文/其他工具不打断链——用户痛点正是"卡 正文 卡
 * 正文 卡"散落；段边界闭合链，跨段不聚）：顺序扫描，族内卡且对象 id 可解析
 * → 归入该对象的链（首卡位置记锚）；同段多对象交错（先 A A B A' B'）各归
 * 各链（锚=各自首卡，A' 并入 A 链——点开可见全部卡，信息不丢）。对象 id
 * 解析失败的族内卡不聚（留主流平铺）。
 */
export function extractExchangeAnchors(
  rows: UiItem[],
  names?: Record<string, string>,
): ExchangeAnchors {
  const byObject = new Map<string, { anchorIdx: number; cards: ExchangeCardLike[] }>();
  for (let i = 0; i < rows.length; i++) {
    const it = rows[i];
    if (!it || it.kind !== 'tool' || !isSubagentExchangeTool(it.tool)) continue;
    const objId = subagentObjectIdOf(it);
    if (!objId) continue;
    let chain = byObject.get(objId);
    if (!chain) {
      chain = { anchorIdx: i, cards: [] };
      byObject.set(objId, chain);
    }
    chain.cards.push(it);
  }
  if (!byObject.size) return new Map();
  const anchors: ExchangeAnchors = new Map();
  for (const chain of byObject.values()) {
    anchors.set(chain.anchorIdx, {
      name: subagentExchangeName(chain.cards, names),
      cards: chain.cards,
      running: chain.cards.some((c) => c.status === 'running'),
    });
  }
  return anchors;
}
