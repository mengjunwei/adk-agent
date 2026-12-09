// 轮次段切分纯函数（轮次段聚合呈现批——根治父子多轮交互 message_subagent 卡
// → 正文 → subagent_status 卡 → … 每轮平铺的割裂感的第一步：段容器）。
//
// 参照机制（ZCode 逆向实证——gvt 轮次分段函数，仓库内禁提参照实现项目名）：
// 每段 = 触发行 + 该轮全部后续行聚合呈现；段头元信息（状态/时长）。
// 我方落地形态：turn_head（Z3 已有）升级为段的开启标记——其后所有行归入段
// 容器直到下一个 turn_head。切段在渲染派生层（chatFlow.deriveRenderItems）
// 做，回放（replayToItems）与流式（applySseEvent）两路 UiItem 经同一派生函数
// ——同形天然成立，状态机零改动（纯前端数据结构重组）。
import type { TurnHeadItem, UiItem } from '@/state/chat';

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
