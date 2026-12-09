// 会话流渲染编排纯函数测试：噪声过滤 + 相邻折叠分组边界。
import { describe, expect, it } from 'vitest';
import { deriveRenderItems, formatWorkDuration } from '@/utils/chatFlow';
import type { UiItem } from '@/state/chat';

function tool(
  id: string,
  name: string,
  status: 'running' | 'ok' | 'failed' | 'unknown' = 'ok',
): UiItem {
  return { kind: 'tool', id, callId: id, tool: name, status, summary: '' };
}
function msg(id: string, role: 'user' | 'assistant', text: string): UiItem {
  return { kind: 'message', id, role, text };
}

describe('deriveRenderItems 分组派生', () => {
  it('连续可分组工具合并 toolGroup，组 key 取组首项 id', () => {
    const items = [tool('t1', 'read_file'), tool('t2', 'shell'), tool('t3', 'grep_files')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(1);
    expect(out[0]?.kind).toBe('toolGroup');
    if (out[0]?.kind === 'toolGroup') {
      expect(out[0].items).toHaveLength(3);
      expect(out[0].key).toBe('t1');
    }
  });

  it('非工具项断开分组边界（不相邻不合并）', () => {
    const items = [tool('t1', 'shell'), msg('m1', 'assistant', '说明'), tool('t2', 'shell')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });

  it('独立工具（ask_user/screenshot）不入组且断开边界', () => {
    const items = [tool('t1', 'shell'), tool('t2', 'ask_user'), tool('t3', 'shell')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });

  it('噪声工具整条过滤（env_probe / get_context_remaining），其余保留', () => {
    const items = [
      tool('t1', 'env_probe'),
      tool('t2', 'shell'),
      tool('t3', 'get_context_remaining'),
      tool('t4', 'read_file'),
    ];
    const out = deriveRenderItems(items);
    // t2/t4 相邻（噪声过滤后）合并一组
    expect(out).toHaveLength(1);
    if (out[0]?.kind === 'toolGroup') expect(out[0].items.map((i) => i.id)).toEqual(['t2', 't4']);
  });

  it('分隔条/交互生命周期卡/错误项按单项透传', () => {
    const items: UiItem[] = [
      { kind: 'divider', id: 'd1', variant: 'compacted' },
      {
        kind: 'interaction',
        id: 'ix1',
        callId: 'c-1',
        tool: 'shell',
        type: 'exec',
        phase: 'settled',
        question: '',
        command: 'ls',
        decision: 'allowed',
        answer: '',
        resultSummary: '',
        resultIsError: false,
      },
      { kind: 'run_error', id: 'e1', envelope: { code: 9001, message: 'm', detail: null, traceId: '' } },
    ];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });

  it('交互生命周期卡不进折叠组（独立单卡——两侧相邻工具不合并）', () => {
    const items: UiItem[] = [
      tool('t1', 'read_file'),
      {
        kind: 'interaction',
        id: 'ix1',
        callId: 'c-1',
        tool: 'shell',
        type: 'exec',
        phase: 'pending',
        question: '',
        command: 'cd',
        decision: null,
        answer: '',
        resultSummary: '',
        resultIsError: false,
      },
      tool('t2', 'grep_files'),
    ];
    const out = deriveRenderItems(items);
    // 交互卡断开分组边界：两侧工具各自独立（不合并跨卡组）
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });
});


describe('formatWorkDuration（Z3 轮次头时长）', () => {
  it('秒/分/时分段中文单位（高位段优先、秒仅末位段带）', () => {
    expect(formatWorkDuration(450)).toBe('1 秒内');
    expect(formatWorkDuration(45_000)).toBe('45 秒');
    expect(formatWorkDuration(185_000)).toBe('3 分 5 秒');
    expect(formatWorkDuration(3_600_000)).toBe('1 时');
    expect(formatWorkDuration(3_725_000)).toBe('1 时 2 分');
    expect(formatWorkDuration(Number.NaN)).toBe('1 秒内');
  });
});

describe('deriveRenderItems 轮次段切分派生（轮次段聚合呈现批）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
  }

  it('turn_head 开段：段头行 first wrap，段内行 wrap 标注 segKey/首末', () => {
    const items = [msg('u1', 'user', '问'), head('th1'), tool('t1', 'shell'), msg('a1', 'assistant', '答'), tool('t2', 'read_file')];
    const out = deriveRenderItems(items);
    // lead：user 行无 wrap
    expect(out[0]).toMatchObject({ kind: 'single', key: 'u1' });
    expect(out[0]?.kind === 'single' && out[0].wrap).toBeUndefined();
    // 段头行（first、非 last——段内有行）
    const headRow = out[1];
    expect(headRow?.kind === 'single' && headRow.item.kind === 'turn_head').toBe(true);
    expect(headRow?.kind === 'single' && headRow.wrap).toEqual({ segKey: 'th1', first: true, last: false });
    // 段内行 wrap.segKey 一致（t2 与 a1 相邻折叠为组——组也带 wrap）
    const rest = out.slice(2);
    expect(rest.every((r) => r.wrap?.segKey === 'th1')).toBe(true);
    expect(rest[0]?.wrap?.first).toBe(true);
    expect(rest[rest.length - 1]?.wrap?.last).toBe(true);
  });

  it('多段切分：下一个 turn_head 开新段（run_finished 不关段）', () => {
    const items = [
      head('th1'),
      tool('t1', 'shell'),
      msg('n1', 'user', '[sub-agent a (id) completed · run r] 通知'),
      head('th2', 'running'),
      tool('t2', 'read_file'),
    ];
    const out = deriveRenderItems(items);
    const segKeys = out.map((r) => r.wrap?.segKey);
    // th1 段含 t1 + 通知行（段延伸），th2 段含 t2
    expect(segKeys.slice(0, 3)).toEqual(['th1', 'th1', 'th1']);
    expect(segKeys.slice(3)).toEqual(['th2', 'th2']);
  });

  it('无 turn_head 旧会话零破坏：所有行无 wrap（平铺形态原样）', () => {
    const items = [tool('t1', 'shell'), tool('t2', 'read_file'), msg('a1', 'assistant', '答')];
    const out = deriveRenderItems(items);
    expect(out.every((r) => r.wrap === undefined)).toBe(true);
    expect(out).toHaveLength(2); // t1+t2 折叠组 + 答气泡
  });

  it('段内噪声过滤后 first/last 以可视行序判定', () => {
    const items = [head('th1'), tool('t1', 'env_probe'), tool('t2', 'shell'), tool('t3', 'read_file')];
    const out = deriveRenderItems(items);
    // 段头 + t2/t3 折叠组（env_probe 过滤）；组 wrap: first=true（可视首行）、last=true（可视末行）
    expect(out).toHaveLength(2);
    const group = out[1];
    expect(group?.kind).toBe('toolGroup');
    expect(group?.wrap).toEqual({ segKey: 'th1', first: true, last: true });
  });

  it('空段（头后紧跟头）段头 last wrap=true', () => {
    const items = [head('th1'), head('th2', 'running'), tool('t1', 'shell')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out[0]?.wrap).toEqual({ segKey: 'th1', first: true, last: true });
    expect(out[1]?.wrap).toEqual({ segKey: 'th2', first: true, last: false });
  });
});

describe('deriveRenderItems 父子链聚合派生（轮次段聚合批）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
  }
  /** 子代理交互族卡（同对象 id 的轮询序列）。 */
  function exCard(
    id: string,
    name: 'message_subagent' | 'subagent_status',
    objId: string,
    status: 'running' | 'ok' = 'ok',
  ): UiItem {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: name,
      status,
      summary: '',
      args: JSON.stringify({ id: objId }),
      response: { id: objId },
    };
  }

  it('段内链卡折叠为 exchange 胶囊（锚在首卡位置，非锚卡摘除主流）', () => {
    const items = [
      head('th1'),
      exCard('c1', 'message_subagent', 'sa-1'),
      msg('a1', 'assistant', '轮询中'),
      exCard('c2', 'subagent_status', 'sa-1'),
      exCard('c3', 'subagent_status', 'sa-1'),
    ];
    // 默认钳制开（权重 4 行超阈值 6→截 2+展开钮）——传 expandedSegs 展开
    // 全行验证聚合形态本体（钳制行为另有专测）
    const expanded = new Set(['th1']);
    const out = deriveRenderItems(items, { expandedSegs: expanded });
    const kinds = out.map((r) => r.kind);
    expect(kinds).toEqual(['single', 'exchange', 'single']);
    // 段头、链胶囊（3 卡）、正文——散落三卡收成一行
    const ex = out[1];
    if (ex?.kind !== 'exchange') return expect.unreachable();
    expect(ex.group.cards.map((c) => c.id)).toEqual(['c1', 'c2', 'c3']);
    expect(ex.key).toBe('c1');
    expect(ex.wrap?.segKey).toBe('th1');
  });

  it('链名走 response.name，缺 response 名时查 subagentNames 快照表', () => {
    const items = [head('th1'), exCard('c1', 'subagent_status', 'sa-7')];
    const bare = deriveRenderItems(items);
    if (bare[1]?.kind !== 'exchange') return expect.unreachable();
    expect(bare[1].group.name).toBeNull();
    const withTable = deriveRenderItems(items, { subagentNames: { 'sa-7': 'file-header-check-2' } });
    const ex = withTable[1];
    if (ex?.kind !== 'exchange') return expect.unreachable();
    expect(ex.group.name).toBe('file-header-check-2');
  });

  it('running 链标注 running（胶囊活动指示）——流式增量追加同函数重算（同形铁律）', () => {
    const replay = [head('th1'), exCard('c1', 'message_subagent', 'sa-1'), exCard('c2', 'subagent_status', 'sa-1')];
    const closed = deriveRenderItems(replay);
    if (closed[1]?.kind !== 'exchange') return expect.unreachable();
    expect(closed[1].group.running).toBe(false);
    // 流式：同 UiItem 形态追加在途卡 → 派生重算链 N 增长 + running 置位
    const live = deriveRenderItems([
      ...replay,
      exCard('c3', 'subagent_status', 'sa-1', 'running'),
    ]);
    if (live[1]?.kind !== 'exchange') return expect.unreachable();
    expect(live[1].group.cards.map((c) => c.id)).toEqual(['c1', 'c2', 'c3']);
    expect(live[1].group.running).toBe(true);
  });

  it('lead 区（无段头）链照常聚合但无 wrap；族外卡不受影响', () => {
    const items = [exCard('c1', 'subagent_status', 'sa-1'), tool('x1', 'shell')];
    const out = deriveRenderItems(items);
    expect(out[0]?.kind).toBe('exchange');
    expect(out[0]?.wrap).toBeUndefined();
    expect(out[1]?.kind).toBe('single');
  });
});
