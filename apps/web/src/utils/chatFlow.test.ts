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
      {
        kind: 'run_error',
        id: 'e1',
        envelope: { code: 9001, message: 'm', detail: null, traceId: '' },
      },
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

describe('deriveRenderItems 轮次模型派生（对齐参照实现 v4 轮次单元）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
  }

  it('轮次行序：用户输入提到状态头之前（参照 userInput 行渲染在段之前）', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '答'),
    ];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 'a1']);
    expect(out[0]?.wrap).toMatchObject({ segKey: 'th1', role: 'user', gap: 'none', last: false });
    expect(out[1]?.wrap).toMatchObject({ segKey: 'th1', role: 'head', gap: 'text' });
    expect(out[2]?.wrap).toMatchObject({ segKey: 'th1', role: 'final', gap: 'text', last: true });
  });

  it('实时路径行序归一：用户消息先落、轮次头后插——用户行归到本轮段首', () => {
    const live = [
      msg('u1', 'user', '问一'),
      head('th1'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '答一'),
      msg('u2', 'user', '问二'),
      head('th2'),
      tool('t2', 'shell'),
      msg('a2', 'assistant', '答二'),
    ];
    const out = deriveRenderItems(live);
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'u2', 'th2', 'a2']);
    expect(out.map((r) => r.wrap?.segKey)).toEqual(['th1', 'th1', 'th1', 'th2', 'th2', 'th2']);
    expect(out.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'user',
      'head',
      'final',
    ]);
    // 与回放路径（头在前、用户消息在后）同形
    const replay = [
      head('th1'),
      msg('u1', 'user', '问一'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '答一'),
    ];
    expect(deriveRenderItems(replay).map((r) => r.key)).toEqual(['u1', 'th1', 'a1']);
  });

  it('完成的轮次默认折叠历史只留最新正文（参照 latest assistantText 恒显）', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '中间说明'),
      tool('t2', 'read_file'),
      msg('a2', 'assistant', '最终答复'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'a2']);
    // 状态头可折叠（确有历史被折起）
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    // 点击状态头展开：历史全量落位（工作行相邻行距收紧 12px，正文行 20px）
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1', 't1', 'a1', 't2', 'a2']);
    expect(expanded.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'history',
      'history',
      'history',
      'final',
    ]);
    expect(expanded.map((r) => r.wrap?.gap)).toEqual([
      'none',
      'text',
      'text',
      'text',
      'text',
      'text',
    ]);
    expect(expanded.at(-1)?.wrap?.last).toBe(true);
    expect(expanded.slice(0, -1).every((r) => r.wrap?.last === false)).toBe(true);
  });

  it('相邻工作行行距收紧（work 12px）——正文行隔断后恢复 text', () => {
    const items = [
      head('th1'),
      tool('t1', 'ask_user'),
      tool('t2', 'shell'),
      tool('t3', 'read_file'),
      msg('a1', 'assistant', '答'),
    ];
    const out = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    // ask_user 独立单卡 + shell/read_file 折叠组
    expect(out.map((r) => r.key)).toEqual(['th1', 't1', 't2', 'a1']);
    expect(out.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'work', 'text']);
  });

  it('运行中的轮次不出状态头：全量展开 + 流尾工作状态行（参照 _An 仅完成后渲染）', () => {
    const items = [
      head('th1', 'running'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '在途'),
    ];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.key)).toEqual(['u1', 't1', 'a1', 'th1-working']);
    expect(out.map((r) => r.wrap?.role)).toEqual(['user', 'history', 'final', 'final']);
    expect(out.map((r) => r.wrap?.segKey)).toEqual(['th1', 'th1', 'th1', 'th1']);
    // 运行中整段不可折叠（历史全量可见）
    expect(out.every((r) => r.wrap?.collapsible !== true)).toBe(true);
    expect(out[3]?.wrap).toMatchObject({ last: true, gap: 'text' });
    // 轮次头无 startedAt、宿主也未注入起点 → 状态行不带实时计时
    const working = out[3];
    expect(working?.kind === 'working' && working.startedAt).toBeUndefined();
    // 宿主注入起点（面板按子代理快照 createdAt）→ 状态行实时计时源
    const injected = deriveRenderItems(items, { runningSince: 1234 });
    const w2 = injected[3];
    expect(w2?.kind === 'working' && w2.startedAt).toBe(1234);
  });

  it('无最新正文的轮次默认全量展开、状态头不可折叠（参照单段无 latest 规则）', () => {
    const items = [head('th1'), msg('u1', 'user', '问'), tool('t1', 'shell')];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 't1']);
    expect(out[1]?.wrap?.collapsible).toBe(false);
    expect(out[2]?.wrap?.role).toBe('history');
  });

  it('历史里的错误行恒显（收起态只留错误行，其余工作行照折）', () => {
    const err: UiItem = {
      kind: 'run_error',
      id: 'e1',
      envelope: { code: 9001, message: 'm', detail: null, traceId: '' },
    };
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      err,
      msg('a1', 'assistant', '出错了'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'e1', 'a1']);
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1', 't1', 'e1', 'a1']);
  });

  it('最新正文之后的工作行同属折叠历史（收起只留正文，展开落正文之后）', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答复'),
      tool('t9', 'subagent_status'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'a1']);
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 't9']);
    expect(expanded.map((r) => r.wrap?.role)).toEqual(['user', 'head', 'final', 'history']);
  });

  it('尾区错误行恒显（收起态不折叠错误）', () => {
    const err: UiItem = {
      kind: 'run_error',
      id: 'e1',
      envelope: { code: 9001, message: 'm', detail: null, traceId: '' },
    };
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '答复'),
      tool('t9', 'subagent_status'),
      err,
    ];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'e1']);
    expect(out[1]?.wrap?.collapsible).toBe(true);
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
    // th1 段含 t1 + 通知行（段延伸——子代理通知行不是用户输入，不提前）；
    // th2 段运行中——无状态头：t2 + 流尾工作状态行
    expect(segKeys).toEqual(['th1', 'th1', 'th1', 'th2', 'th2']);
    expect(out.map((r) => r.key)).toEqual(['th1', 't1', 'n1', 't2', 'th2-working']);
  });

  it('无 turn_head 旧会话零破坏：所有行无 wrap（平铺形态原样）', () => {
    const items = [tool('t1', 'shell'), tool('t2', 'read_file'), msg('a1', 'assistant', '答')];
    const out = deriveRenderItems(items);
    expect(out.every((r) => r.wrap === undefined)).toBe(true);
    expect(out).toHaveLength(2); // t1+t2 折叠组 + 答气泡
  });

  it('段内噪声过滤后行位以可视行序判定', () => {
    const items = [
      head('th1'),
      tool('t1', 'env_probe'),
      tool('t2', 'shell'),
      tool('t3', 'read_file'),
    ];
    const out = deriveRenderItems(items);
    // 段头 + t2/t3 折叠组（env_probe 过滤）；无最新正文 → 默认展开
    expect(out).toHaveLength(2);
    const group = out[1];
    expect(group?.kind).toBe('toolGroup');
    expect(group?.wrap).toEqual({
      segKey: 'th1',
      role: 'history',
      gap: 'text',
      last: true,
      collapsible: false,
    });
  });

  it('空段（头后紧跟头）：空段头自身即末行；运行中的空段无头、仅流尾工作状态行', () => {
    const items = [head('th1'), head('th2', 'running'), tool('t1', 'shell')];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.key)).toEqual(['th1', 't1', 'th2-working']);
    expect(out).toHaveLength(3);
    expect(out[0]?.wrap).toEqual({
      segKey: 'th1',
      role: 'head',
      gap: 'none',
      last: true,
      collapsible: false,
    });
    // 运行中的空段：无状态头行——工具卡即段首行，工作状态行收尾
    expect(out[1]?.wrap).toEqual({
      segKey: 'th2',
      role: 'history',
      gap: 'none',
      last: false,
      collapsible: false,
    });
    expect(out[2]?.wrap).toMatchObject({ segKey: 'th2', role: 'final', last: true });
  });
});

describe('deriveRenderItems 隐式轮次（无 run 起止行的流——子会话面板/旧会话）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return {
      kind: 'turn_head',
      id,
      state,
      ...(state === 'done' ? { durationMs: 45_000 } : {}),
    };
  }
  const ts = (id: string, role: 'user' | 'assistant', text: string, at: string): UiItem => ({
    kind: 'message',
    id,
    role,
    text,
    timestamp: at,
  });

  it('按用户输入切轮次并补隐式状态头：气泡 → 状态头（首末时间戳差）→ 最新正文', () => {
    const items: UiItem[] = [
      ts('u1', 'user', '任务一', '2026-12-09T04:46:59.900Z'),
      tool('t1', 'shell'),
      ts('a1', 'assistant', '过程说明', '2026-12-09T04:47:07.400Z'),
      ts('u2', 'user', '任务二', '2026-12-09T04:52:20.000Z'),
      tool('t2', 'shell'),
      ts('a2', 'assistant', '最终报告', '2026-12-09T04:52:24.500Z'),
    ];
    const out = deriveRenderItems(items);
    // 两轮各自：用户气泡 → 隐式头 → 最新正文（工具卡/中间正文折进历史）
    expect(out.map((r) => r.key)).toEqual([
      'u1',
      'th-implicit-u1',
      'a1',
      'u2',
      'th-implicit-u2',
      'a2',
    ]);
    expect(out.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'user',
      'head',
      'final',
    ]);
    const heads = out.filter((r) => r.kind === 'single' && r.item.kind === 'turn_head');
    expect(
      heads[0]?.kind === 'single' && heads[0].item.kind === 'turn_head' && heads[0].item.state,
    ).toBe('done');
    expect(
      heads[0]?.kind === 'single' && heads[0].item.kind === 'turn_head' && heads[0].item.durationMs,
    ).toBe(7500);
    expect(heads[1]?.wrap?.collapsible).toBe(true);
    // 展开末轮：工具卡落位
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th-implicit-u2']) });
    expect(expanded.map((r) => r.key)).toEqual([
      'u1',
      'th-implicit-u1',
      'a1',
      'u2',
      'th-implicit-u2',
      't2',
      'a2',
    ]);
  });

  it('末轮在途由宿主注入（间隙态不回落 done）：无状态头、历史全量、流尾状态行带轮次起点', () => {
    const items: UiItem[] = [
      ts('u1', 'user', '任务', '2026-12-09T04:46:59.000Z'),
      tool('t1', 'shell'),
      ts('a1', 'assistant', '在途', '2026-12-09T04:47:07.000Z'),
    ];
    const out = deriveRenderItems(items, { lastTurnRunning: true });
    // 运行中不出状态头（隐式头仅派生不入流）——用户气泡 → 历史全量 → 流尾状态行
    expect(out.map((r) => r.key)).toEqual(['u1', 't1', 'a1', 'th-implicit-u1-working']);
    expect(out.map((r) => r.wrap?.role)).toEqual(['user', 'history', 'final', 'final']);
    expect(out.every((r) => r.wrap?.collapsible !== true)).toBe(true);
    // 状态行计时起点 = 隐式轮次头 startedAt（本轮首个时间戳）
    const working = out[3];
    expect(working?.kind === 'working' && working.startedAt).toBe(
      Date.parse('2026-12-09T04:46:59.000Z'),
    );
  });

  it('整流无轮次（空流/仅工作行）而在途：状态行兜底挂流尾，独立成段', () => {
    const out = deriveRenderItems([], { lastTurnRunning: true, runningSince: 500 });
    expect(out).toHaveLength(1);
    expect(out[0]).toMatchObject({ kind: 'working', key: 'working-tail', startedAt: 500 });
    expect(out[0]?.wrap).toEqual({
      segKey: 'working-tail',
      role: 'final',
      gap: 'none',
      last: true,
      collapsible: false,
    });
    // 非在途：空流零输出
    expect(deriveRenderItems([])).toEqual([]);
  });

  it('无时间戳落 plain（已处理）；流里已有显式轮次头则不补隐式头', () => {
    const plain = deriveRenderItems([msg('u1', 'user', '问'), msg('a1', 'assistant', '答')]);
    const headRow = plain[1];
    expect(
      headRow?.kind === 'single' && headRow.item.kind === 'turn_head' && headRow.item.state,
    ).toBe('plain');
    const explicit = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答'),
    ]);
    expect(explicit.map((r) => r.key)).toEqual(['u1', 'th1', 'a1']);
  });

  it('子代理通知行不是用户输入——不切轮次', () => {
    const items: UiItem[] = [
      ts('u1', 'user', '任务', '2026-12-09T04:46:59.000Z'),
      tool('t1', 'shell'),
      msg('n1', 'user', '[sub-agent a (id) completed · run r] 通知'),
      ts('a1', 'assistant', '报告', '2026-12-09T04:47:07.000Z'),
    ];
    const out = deriveRenderItems(items);
    expect(out.filter((r) => r.kind === 'single' && r.item.kind === 'turn_head')).toHaveLength(1);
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
    // 完成轮次默认折叠历史——传 expandedSegs 展开全行验证聚合形态本体
    //（折叠时链胶囊随历史折起，只剩状态头 + 最新正文）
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
    const withTable = deriveRenderItems(items, {
      subagentNames: { 'sa-7': 'file-header-check-2' },
    });
    const ex = withTable[1];
    if (ex?.kind !== 'exchange') return expect.unreachable();
    expect(ex.group.name).toBe('file-header-check-2');
  });

  it('running 链标注 running（胶囊活动指示）——流式增量追加同函数重算（同形铁律）', () => {
    const replay = [
      head('th1'),
      exCard('c1', 'message_subagent', 'sa-1'),
      exCard('c2', 'subagent_status', 'sa-1'),
    ];
    const closed = deriveRenderItems(replay);
    if (closed[1]?.kind !== 'exchange') return expect.unreachable();
    expect(closed[1].group.running).toBe(false);
    // 流式：同 UiItem 形态追加在途卡 → 派生重算链 N 增长 + running 置位
    const live = deriveRenderItems([...replay, exCard('c3', 'subagent_status', 'sa-1', 'running')]);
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
