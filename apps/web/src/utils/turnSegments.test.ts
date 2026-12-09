// 轮次段切分纯函数测试（轮次段聚合呈现批）：turn_head 开段 / 段边界 /
// run_finished 不关段 / 无头旧会话零破坏。口径锚 utils/turnSegments.splitTurnSegments。
import { describe, expect, it } from 'vitest';
import { splitTurnSegments } from '@/utils/turnSegments';
import type { UiItem } from '@/state/chat';

function head(id: string, state: 'running' | 'done' | 'interrupted' | 'plain' = 'done'): UiItem {
  return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
}
function tool(id: string, name: string): UiItem {
  return { kind: 'tool', id, callId: id, tool: name, status: 'ok', summary: '' };
}
function msg(id: string, role: 'user' | 'assistant', text: string): UiItem {
  return { kind: 'message', id, role, text };
}

describe('splitTurnSegments 轮次段切分', () => {
  it('turn_head 开段：其后行归段直到下一个 turn_head', () => {
    const items = [
      msg('u1', 'user', '问题'),
      head('th1'),
      tool('t1', 'read_file'),
      msg('a1', 'assistant', '正文'),
      head('th2', 'running'),
      tool('t2', 'shell'),
    ];
    const { lead, segs } = splitTurnSegments(items);
    // lead = 首段头前的 user 行
    expect(lead.map((i) => i.id)).toEqual(['u1']);
    expect(segs).toHaveLength(2);
    expect(segs[0]?.key).toBe('th1');
    expect(segs[0]?.rows.map((i) => i.id)).toEqual(['t1', 'a1']);
    expect(segs[1]?.key).toBe('th2');
    expect(segs[1]?.rows.map((i) => i.id)).toEqual(['t2']);
    // 段头本体不进 rows（渲染层段头行单独装配）
    expect(segs[0]?.head.id).toBe('th1');
  });

  it('run_finished 后的行延伸上一段（段边界只有 turn_head——通知行/收尾卡归上一段容器）', () => {
    // run_finished 不是 UiItem（回放收敛为头状态）——段间游离行（子代理通知
    // user 行 + 验证工具卡）语义属上一轮：真机 parent-events ordinal 23-28 口径
    const items = [
      head('th1'),
      tool('t1', 'shell'),
      msg('n1', 'user', '[sub-agent a (id) completed · run r] 报告'),
      tool('t2', 'read_file'),
    ];
    const { segs } = splitTurnSegments(items);
    expect(segs).toHaveLength(1);
    expect(segs[0]?.rows.map((i) => i.id)).toEqual(['t1', 'n1', 't2']);
  });

  it('无 turn_head 的旧会话全落 lead（零破坏——平铺形态原样）', () => {
    const items = [msg('u1', 'user', '问'), tool('t1', 'shell'), msg('a1', 'assistant', '答')];
    const { lead, segs } = splitTurnSegments(items);
    expect(segs).toHaveLength(0);
    expect(lead).toHaveLength(3);
  });

  it('空流切分：lead 与 segs 全空', () => {
    expect(splitTurnSegments([])).toEqual({ lead: [], segs: [] });
  });

  it('空段（头后紧跟下一个头）rows 为空——渲染层段头 last wrap 的判定源', () => {
    const items = [head('th1'), head('th2'), tool('t1', 'shell')];
    const { segs } = splitTurnSegments(items);
    expect(segs).toHaveLength(2);
    expect(segs[0]?.rows).toHaveLength(0);
    expect(segs[1]?.rows.map((i) => i.id)).toEqual(['t1']);
  });
});
