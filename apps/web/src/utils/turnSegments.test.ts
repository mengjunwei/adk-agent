// 轮次段切分与父子交互链聚合纯函数测试（轮次段聚合呈现批）：turn_head 开段 /
// 段边界 / run_finished 不关段 / 无头旧会话零破坏 / 链聚合判定（对象 id 锚、
// 族互通、正文不打断、跨对象分链、无 id 不聚）。口径锚 utils/turnSegments。
import { describe, expect, it } from 'vitest';
import {
  extractExchangeAnchors,
  isSubagentExchangeTool,
  splitTurnSegments,
  subagentExchangeName,
  subagentObjectIdOf,
} from '@/utils/turnSegments';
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

describe('父子交互链聚合（轮次段聚合批——段内特化）', () => {
  /** 子代理交互族卡（真机 01a2589e…9a8e ordinal 125/132/139 形态）。 */
  function exCard(
    id: string,
    name: 'message_subagent' | 'subagent_status',
    objId: string,
    opts?: { status?: 'running' | 'ok'; responseName?: string; noArgs?: boolean },
  ): UiItem {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: name,
      status: opts?.status ?? 'ok',
      summary: '',
      args: opts?.noArgs ? undefined : JSON.stringify({ id: objId, message: '任务' }),
      response: { id: objId, ...(opts?.responseName ? { name: opts.responseName } : {}) },
    };
  }

  it('同对象 id 的族内卡聚一条链：锚=链首卡下标，message/status 交替互通', () => {
    const rows = [
      exCard('c1', 'message_subagent', 'sa-1'),
      msg('a1', 'assistant', '已下发'),
      exCard('c2', 'subagent_status', 'sa-1'),
      exCard('c3', 'subagent_status', 'sa-1'),
    ];
    const anchors = extractExchangeAnchors(rows);
    expect(anchors.size).toBe(1);
    const g = anchors.get(0);
    expect(g?.cards.map((c) => c.id)).toEqual(['c1', 'c2', 'c3']);
    expect(g?.running).toBe(false);
  });

  it('正文/其他工具不打断链（卡-正文-卡-卡 归同链——散落痛点根治面）', () => {
    const rows = [
      exCard('c1', 'message_subagent', 'sa-1'),
      msg('a1', 'assistant', '轮询中'),
      exCard('c2', 'subagent_status', 'sa-1'),
      tool('x1', 'read_file'),
      exCard('c3', 'subagent_status', 'sa-1'),
    ];
    const anchors = extractExchangeAnchors(rows);
    expect(anchors.get(0)?.cards.map((c) => c.id)).toEqual(['c1', 'c2', 'c3']);
  });

  it('不同对象 id 各成链；链中任一卡 running → 链 running', () => {
    const rows = [
      exCard('c1', 'message_subagent', 'sa-1'),
      exCard('c2', 'subagent_status', 'sa-2', { status: 'running' }),
    ];
    const anchors = extractExchangeAnchors(rows);
    expect(anchors.size).toBe(2);
    expect(anchors.get(0)?.cards.map((c) => c.id)).toEqual(['c1']);
    expect(anchors.get(1)?.cards.map((c) => c.id)).toEqual(['c2']);
    expect(anchors.get(1)?.running).toBe(true);
  });

  it('无对象 id 的族内卡不聚（保守——留主流平铺信息不丢）', () => {
    const rows = [exCard('c1', 'subagent_status', 'sa-1', { noArgs: true, responseName: undefined })];
    // response.id 仍在 → 兜底可聚；args 与 response 双缺才不聚
    const withResponse = extractExchangeAnchors(rows);
    expect(withResponse.size).toBe(1);
    const orphan: UiItem = {
      kind: 'tool',
      id: 'c2',
      callId: 'call-c2',
      tool: 'subagent_status',
      status: 'ok',
      summary: '',
    };
    expect(extractExchangeAnchors([orphan]).size).toBe(0);
  });

  it('族外工具（含 start_subagent）不入链', () => {
    const rows = [
      tool('s1', 'start_subagent'),
      tool('r1', 'read_file'),
      exCard('c1', 'subagent_status', 'sa-1'),
    ];
    const anchors = extractExchangeAnchors(rows);
    expect(anchors.size).toBe(1);
    expect(anchors.get(2)?.cards.map((c) => c.id)).toEqual(['c1']);
  });

  it('对象 id 提取：args.id 优先、response.id 兜底', () => {
    expect(subagentObjectIdOf({ args: '{"id":"sa-9"}', response: { id: 'ignored' } })).toBe('sa-9');
    expect(subagentObjectIdOf({ response: { id: 'sa-8' } })).toBe('sa-8');
    expect(subagentObjectIdOf({})).toBeNull();
  });

  it('族判定与名字派生：response.name 优先、快照名表兜底、双缺回落 null', () => {
    expect(isSubagentExchangeTool('message_subagent')).toBe(true);
    expect(isSubagentExchangeTool('subagent_status')).toBe(true);
    expect(isSubagentExchangeTool('start_subagent')).toBe(false);
    expect(isSubagentExchangeTool('shell')).toBe(false);
    const cards = [
      { args: '{"id":"sa-1"}', response: { id: 'sa-1' } },
      { args: '{"id":"sa-1"}', response: { id: 'sa-1', name: 'file-header-check-2' } },
    ];
    expect(subagentExchangeName(cards)).toBe('file-header-check-2');
    expect(subagentExchangeName(cards.slice(0, 1), { 'sa-1': '快照名' })).toBe('快照名');
    expect(subagentExchangeName([{ args: '{"id":"sa-x"}', response: {} }])).toBeNull();
  });
});
