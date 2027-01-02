// 会话流渲染编排纯函数测试：噪声过滤 + 相邻折叠分组边界。
import { describe, expect, it } from 'vitest';
import {
  deriveRenderItems,
  formatLiveElapsed,
  formatWorkDuration,
  isAlwaysVisibleRow,
} from '@/utils/chatFlow';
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

  it('纯留言板摘要的用户行整行不出（系统注入的引导行——不留空白行，轮切段仍以它为界）', () => {
    const DIGEST =
      'Message board: 1 channels, 0 unread notices. Use get_channels/list_threads to browse.';
    const head = (id: string): UiItem => ({ kind: 'turn_head', id, state: 'done' });
    // resume 空轮：本轮 user turn 只有摘要行
    const resumed = deriveRenderItems([
      head('th2'),
      msg('u2', 'user', DIGEST),
      msg('a2', 'assistant', '继续执行'),
    ]);
    expect(resumed.map((r) => r.key)).toEqual(['th2', 'a2', 'th2:actions']);
    // 前一轮正常用户行不受影响；摘要后的非信封正文保留在用户行（来信信封的剥离
    // 在 MessageBubble 渲染层——派生层行序不变）
    const mixed = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '开始'),
      msg('a1', 'assistant', '好的'),
      head('th2'),
      msg('u2', 'user', `\n${DIGEST}\n[channel] 某信封正文`),
      msg('a2', 'assistant', '继续执行'),
    ]);
    expect(mixed.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'th1:actions',
      'u2',
      'th2',
      'a2',
      'th2:actions',
    ]);
    // 摘要 + 来信（本轮无用户发言）：行保留——渲染成来信行（MessageBubble 剥出
    // 气泡），派生层不得按纯摘要整行滤除，否则来信丢失
    const lettered = deriveRenderItems([
      head('th3'),
      msg(
        'u3',
        'user',
        `${DIGEST}\n[board/general] 01a25dfa-ee08-71b5-a34c-55271f2ec483 posted a new message: 文档已更新`,
      ),
      msg('a3', 'assistant', '收到，我看一下'),
    ]);
    expect(lettered.map((r) => r.key)).toEqual(['u3', 'th3', 'a3', 'th3:actions']);
    expect(lettered[0]?.wrap?.role).toBe('user');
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

describe('formatLiveElapsed（流尾工作中行，参照 W1t）', () => {
  it('秒位恒出：时 / 分（有时或分才出）之后秒总带；不足 1 秒计 1 秒', () => {
    expect(formatLiveElapsed(450)).toBe('1 秒');
    expect(formatLiveElapsed(121_000)).toBe('2 分 1 秒');
    expect(formatLiveElapsed(3_725_000)).toBe('1 时 2 分 5 秒');
    expect(formatLiveElapsed(Number.NaN)).toBe('1 秒');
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
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
    expect(out[0]?.wrap).toMatchObject({ segKey: 'th1', role: 'user', gap: 'none', last: false });
    expect(out[1]?.wrap).toMatchObject({ segKey: 'th1', role: 'head', gap: 'text' });
    expect(out[2]?.wrap).toMatchObject({ segKey: 'th1', role: 'final', gap: 'text', last: false });
    // 轮次操作条是段尾独立行（参照 Ykn 是轮次容器的末位子项，吃 section 的
    // gap-5）：携带最新助手正文
    expect(out[3]).toMatchObject({ kind: 'turnActions', key: 'th1:actions', item: { id: 'a1' } });
    expect(out[3]?.wrap).toMatchObject({ segKey: 'th1', role: 'final', gap: 'text', last: true });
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
    expect(out.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'th1:actions',
      'u2',
      'th2',
      'a2',
      'th2:actions',
    ]);
    expect(out.map((r) => r.wrap?.segKey)).toEqual([
      'th1',
      'th1',
      'th1',
      'th1',
      'th2',
      'th2',
      'th2',
      'th2',
    ]);
    expect(out.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'final',
      'user',
      'head',
      'final',
      'final',
    ]);
    // 与回放路径（头在前、用户消息在后）同形
    const replay = [
      head('th1'),
      msg('u1', 'user', '问一'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '答一'),
    ];
    expect(deriveRenderItems(replay).map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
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
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'a2', 'th1:actions']);
    // 状态头可折叠（确有历史被折起）
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    // 点击状态头展开：历史收进内嵌块（与最终正文分区——块单行承载，块内紧凑
    // 行距由容器承担）；状态头 → 块、块/工作行 → 最新正文、最新正文 → 操作条
    // 20px（参照实现盒模型）
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    // 展开态整体块（键=段 key，替代独立头行）：状态头与历史同卡
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1:open', 'a2', 'th1:actions']);
    expect(expanded.map((r) => r.wrap?.role)).toEqual(['user', 'head', 'final', 'final']);
    expect(expanded.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'text', 'text']);
    const block = expanded[1];
    expect(block?.kind).toBe('turnBlock');
    if (block?.kind === 'turnBlock') {
      expect(block.head.id).toBe('th1');
      expect(block.rows.map((r) => r.key)).toEqual(['t1', 'a1', 't2']);
    }
    expect(expanded.at(-1)?.wrap?.last).toBe(true);
    expect(expanded.slice(0, -1).every((r) => r.wrap?.last === false)).toBe(true);
  });

  it('相邻工作行行距收紧（work 16px）——最新正文行恢复 text', () => {
    const items = [
      head('th1'),
      tool('t1', 'ask_user'),
      tool('t2', 'shell'),
      tool('t3', 'read_file'),
      msg('a1', 'assistant', '答'),
    ];
    const out = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    // ask_user 独立单卡 + shell/read_file 折叠组——展开态与状态头同收进整体块
    expect(out.map((r) => r.key)).toEqual(['th1:open', 'a1', 'th1:actions']);
    expect(out.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'text']);
    const block = out[0];
    if (block?.kind === 'turnBlock') expect(block.rows.map((r) => r.key)).toEqual(['t1', 't2']);
  });

  it('最新正文之后的工作行：正文 → 工作行 20px、工作行之间 16px；段中用户输入按用户行距', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '最终答复'),
      // ask_user 不入折叠组——两张独立卡，逐卡落位可逐行验行距
      tool('t2', 'ask_user'),
      tool('t3', 'ask_user'),
    ];
    const out = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    // 正文之前的历史与状态头同收进整体块；正文之后的工作行仍在块外逐行落位
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1:open', 'a1', 't2', 't3', 'th1:actions']);
    expect(out.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'history',
      'history',
      'final',
    ]);
    expect(out.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'text', 'text', 'work', 'text']);
    // 段中用户输入（steer 落在本轮）：不是 work item，前后按 20px 兄弟行距
    const steered = deriveRenderItems(
      [
        head('th1'),
        msg('u1', 'user', '问'),
        tool('t1', 'shell'),
        msg('u2', 'user', '补充'),
        tool('t2', 'shell'),
        msg('a1', 'assistant', '答'),
      ],
      { expandedSegs: new Set(['th1']) },
    );
    // 段中用户输入切开整体块（用户裁定：用户消息贴内容区右缘——气泡不进块，
    // 块内右对齐只到块内缘）：块只收首个用户输入前的工作行，其后行平铺且用户行
    // 恒挂 'user' 角色（不进 content-col 收窄列宽）
    expect(steered.map((r) => r.key)).toEqual([
      'u1',
      'th1:open',
      'u2',
      't2',
      'a1',
      'th1:actions',
    ]);
    const steeredBlock = steered[1];
    if (steeredBlock?.kind === 'turnBlock')
      expect(steeredBlock.rows.map((r) => r.key)).toEqual(['t1']);
    expect(steered.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'user',
      'history',
      'final',
      'final',
    ]);
    expect(steered.map((r) => r.wrap?.gap)).toEqual([
      'none',
      'text',
      'text',
      'text',
      'text',
      'text',
    ]);
  });

  it('运行中的轮次不出状态头：全量展开 + 流尾工作状态行（参照 _An 仅完成后渲染）', () => {
    const items = [
      head('th1', 'running'),
      msg('u1', 'user', '问'),
      tool('t1', 'shell'),
      msg('a1', 'assistant', '在途'),
    ];
    const out = deriveRenderItems(items);
    // 运行中不挂操作条（参照 Rvt：w = !running && 尾行是正文 ? 尾行 : undefined，
    // 在途轮次 w 恒空 → ee && w 不成立；此前运行中也挂一条不可见操作条占位，
    // 流尾工作状态行被顶离正文）——流尾即工作状态行，整段收口
    expect(out.map((r) => r.key)).toEqual(['u1', 't1', 'a1', 'th1-working']);
    expect(out.map((r) => r.wrap?.role)).toEqual(['user', 'history', 'final', 'final']);
    expect(out.map((r) => r.wrap?.segKey)).toEqual(['th1', 'th1', 'th1', 'th1']);
    // 运行中整段不可折叠（历史全量可见）
    expect(out.every((r) => r.wrap?.collapsible !== true)).toBe(true);
    // 流尾工作状态行是 loading slot（恒 12px），轮次末行收口
    expect(out[3]?.wrap).toMatchObject({ last: true, gap: 'slot' });
    // 轮次头无 startedAt、宿主也未注入起点 → 状态行不带实时计时
    const working = out[3];
    expect(working?.kind === 'working' && working.startedAt).toBeUndefined();
    // 宿主注入起点（面板按子代理快照 createdAt）→ 状态行实时计时源
    const injected = deriveRenderItems(items, { runningSince: 1234 });
    const w2 = injected[3];
    expect(w2?.kind === 'working' && w2.startedAt).toBe(1234);
  });

  it('轮次操作条：轮次完成且最新助手正文完成后才挂段尾；运行中 / 流式在途正文 / 无正文轮次不挂', () => {
    const done = [head('th1'), msg('u1', 'user', '问'), msg('a1', 'assistant', '答')];
    expect(deriveRenderItems(done).at(-1)).toMatchObject({
      kind: 'turnActions',
      key: 'th1:actions',
      item: { id: 'a1', role: 'assistant' },
    });
    // 流式在途：正文未定不挂（参照 w.state === 'complete' 才出 Ykn）
    const streaming: UiItem[] = [
      head('th1', 'running'),
      msg('u1', 'user', '问'),
      { kind: 'message', id: 'a1', role: 'assistant', text: '在途', streaming: true },
    ];
    expect(deriveRenderItems(streaming).map((r) => r.kind)).toEqual([
      'single',
      'single',
      'working',
    ]);
    // 运行中即使正文已落定（其后工具行在途）也不挂
    const settledMidRun: UiItem[] = [
      head('th1', 'running'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '先看一下'),
      tool('t1', 'glob_files'),
    ];
    expect(deriveRenderItems(settledMidRun).map((r) => r.kind)).toEqual([
      'single',
      'single',
      'single',
      'working',
    ]);
    // 无助手正文的轮次不挂
    const noText = [head('th1'), msg('u1', 'user', '问'), tool('t1', 'shell')];
    expect(deriveRenderItems(noText).some((r) => r.kind === 'turnActions')).toBe(false);
  });

  it('轮次操作条行距：正文 / 其后工作行之后都是 20px（参照 section gap-5）；运行中流尾无操作条', () => {
    const afterWork = deriveRenderItems(
      [
        head('th1'),
        msg('u1', 'user', '问'),
        msg('a1', 'assistant', '答'),
        tool('t9', 'subagent_status'),
      ],
      { expandedSegs: new Set(['th1']) },
    );
    expect(afterWork.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 't9', 'th1:actions']);
    expect(afterWork.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'text', 'text', 'text']);
    // 运行中：工作状态行是段尾末行（无操作条占位）
    const afterSlot = deriveRenderItems([
      head('th1', 'running'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答'),
    ]);
    expect(afterSlot.map((r) => r.key)).toEqual(['u1', 'a1', 'th1-working']);
    expect(afterSlot.map((r) => r.wrap?.gap)).toEqual(['none', 'text', 'slot']);
    expect(afterSlot.at(-1)?.wrap?.last).toBe(true);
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
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'e1', 'a1', 'th1:actions']);
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    // 展开态错误行随历史进整体块（块内一并可见）
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1:open', 'a1', 'th1:actions']);
    const block = expanded[1];
    if (block?.kind === 'turnBlock') expect(block.rows.map((r) => r.key)).toEqual(['t1', 'e1']);
  });

  it('最新正文之后的工作行同属折叠历史（收起只留正文，展开落正文之后）', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答复'),
      tool('t9', 'subagent_status'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
    expect(collapsed[1]?.wrap?.collapsible).toBe(true);
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    expect(expanded.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 't9', 'th1:actions']);
    expect(expanded.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'history',
      'final',
    ]);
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
    expect(out.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'e1', 'th1:actions']);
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
    // th1 段含 t1（通知行被派生层滤除不进消息流，段边界不受影响）；
    // th2 段运行中——无状态头：t2 + 流尾工作状态行
    expect(segKeys).toEqual(['th1', 'th1', 'th2', 'th2']);
    expect(out.map((r) => r.key)).toEqual(['th1', 't1', 't2', 'th2-working']);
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
      'th-implicit-u1:actions',
      'u2',
      'th-implicit-u2',
      'a2',
      'th-implicit-u2:actions',
    ]);
    expect(out.map((r) => r.wrap?.role)).toEqual([
      'user',
      'head',
      'final',
      'final',
      'user',
      'head',
      'final',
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
      'th-implicit-u1:actions',
      'u2',
      'th-implicit-u2:open',
      'a2',
      'th-implicit-u2:actions',
    ]);
  });

  it('末轮在途由宿主注入（间隙态不回落 done）：无状态头、历史全量、流尾状态行带轮次起点', () => {
    const items: UiItem[] = [
      ts('u1', 'user', '任务', '2026-12-09T04:46:59.000Z'),
      tool('t1', 'shell'),
      ts('a1', 'assistant', '在途', '2026-12-09T04:47:07.000Z'),
    ];
    const out = deriveRenderItems(items, { lastTurnRunning: true });
    // 运行中不出状态头（隐式头仅派生不入流）、不挂操作条——用户气泡 → 历史全量
    // → 流尾状态行收口
    expect(out.map((r) => r.key)).toEqual(['u1', 't1', 'a1', 'th-implicit-u1-working']);
    expect(out.map((r) => r.wrap?.role)).toEqual(['user', 'history', 'final', 'final']);
    expect(out.every((r) => r.wrap?.collapsible !== true)).toBe(true);
    expect(out.at(-1)?.wrap?.last).toBe(true);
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
    expect(explicit.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
  });

  it('子代理通知行不是用户输入——但它触发的续跑自成一轮（参照 backgroundResult 来源轮）', () => {
    // 通知续跑没有 run 起止行：此前并进上一轮，对最后一条通知的回复成了那一轮的
    // 最终正文，真正的主回答被折进历史（用户实测）
    const NOTICE = (id: string, name: string, at: string): UiItem =>
      ts(
        id,
        'user',
        `[sub-agent ${name} (01a25dfa-ee08-71b5-a34c-55271f2ec483) completed · run r1] 通知`,
        at,
      );
    const items: UiItem[] = [
      ts('u1', 'user', '任务', '2026-12-10T03:23:31.000Z'),
      ts('a1', 'assistant', '已派出子代理', '2026-12-10T03:24:23.000Z'),
      NOTICE('n1', 'researcher', '2026-12-10T03:38:15.000Z'),
      tool('t1', 'glob_files'),
      ts('a2', 'assistant', '调研完成', '2026-12-10T03:39:04.000Z'),
    ];
    const out = deriveRenderItems(items);
    // 任务轮的最终正文回到主回答；通知续跑轮 = 带来源的状态头 → 回复
    //（通知行本身被派生层滤除不进消息流——状态头承载「✓ 名称 · 已工作 N 秒」）
    expect(out.map((r) => r.key)).toEqual([
      'u1',
      'th-implicit-u1',
      'a1',
      'th-implicit-u1:actions',
      'th-implicit-n1',
      'a2',
      'th-implicit-n1:actions',
    ]);
    // 续跑轮时长 = 通知行 → 末条回复；任务轮不再被续跑回复撑长
    const headOf = (id: string) => {
      const r = out.find((x) => x.key === id);
      return r?.kind === 'single' && r.item.kind === 'turn_head' ? r.item : null;
    };
    expect(headOf('th-implicit-u1')).toMatchObject({ state: 'done', durationMs: 52_000 });
    expect(headOf('th-implicit-n1')).toMatchObject({
      state: 'done',
      durationMs: 49_000,
      // 来源标注：隐式头从通知行解析（名称 + 状态 → ✓/✗ 图标与着色）
      source: { name: 'researcher', status: 'completed' },
    });
  });

  it('通知续跑切轮边界：有显式轮次头的回放流同样切；连续通知不切空轮；流尾未回复 / 其后紧接新轮次头的通知不切', () => {
    const N = (id: string, name: string): UiItem =>
      msg(id, 'user', `[sub-agent ${name} (id-${id}) completed · run r] 通知`);
    // 连续通知轮展示归组：b/c 两条纯确认轮（思考 + 单条确认正文）并为一轮——
    // 来源成组 [b, c]，最末确认语为可见正文，另一条折进历史
    const replay = [
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '调研完成'),
      N('n1', 'b'),
      { kind: 'reasoning' as const, id: 'r1', text: '确认 b', durationMs: 500 },
      msg('a2', 'assistant', '这是 b 的完成通知'),
      N('n2', 'c'),
      { kind: 'reasoning' as const, id: 'r2', text: '确认 c', durationMs: 500 },
      msg('a3', 'assistant', '这是 c 的完成通知'),
    ];
    // 连续通知轮展示归组：b/c 两条纯确认轮（正文单发、无工作行）并为一轮——
    // 来源成组 [b, c]，最末确认语为可见正文，另一条折进历史
    const replayOut = deriveRenderItems(replay);
    expect(replayOut.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'th1:actions',
      'th-implicit-n1',
      'a3',
      'th-implicit-n1:actions',
    ]);
    const headOf = (out: ReturnType<typeof deriveRenderItems>, id: string) => {
      const r = out.find((x) => x.key === id);
      return r?.kind === 'single' && r.item.kind === 'turn_head' ? r.item : null;
    };
    expect(headOf(replayOut, 'th-implicit-n1')?.sources?.map((s) => s.name)).toEqual(['b', 'c']);
    // 同批归组（实质轮 + 确认轮）：主回答（实质轮最终正文）收尾在后，确认语折历史
    const burst = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '已派出'),
      ts(
        'n1',
        'user',
        '[sub-agent concepts (id-1) completed · run r] 通知',
        '2026-12-10T03:38:15.000Z',
      ),
      tool('t1', 'glob_files'),
      ts('a2', 'assistant', '调研完成：汇总报告', '2026-12-10T03:39:04.000Z'),
      ts(
        'n2',
        'user',
        '[sub-agent frameworks (id-2) completed · run r] 通知',
        '2026-12-10T03:39:04.300Z',
      ),
      { kind: 'reasoning' as const, id: 'r2', text: '确认 frameworks', durationMs: 600 },
      ts('a3', 'assistant', '这是 frameworks 的完成通知', '2026-12-10T03:39:08.000Z'),
      ts(
        'n3',
        'user',
        '[sub-agent trends (id-3) completed · run r] 通知',
        '2026-12-10T03:39:08.300Z',
      ),
      { kind: 'reasoning' as const, id: 'r3', text: '确认 trends', durationMs: 400 },
      ts('a4', 'assistant', '这是 trends 的完成通知', '2026-12-10T03:39:12.000Z'),
    ]);
    expect(burst.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'th1:actions',
      'th-implicit-n1',
      'a2',
      'th-implicit-n1:actions',
    ]);
    const burstHead = headOf(burst, 'th-implicit-n1');
    expect(burstHead?.sources?.map((s) => s.name)).toEqual(['concepts', 'frameworks', 'trends']);
    expect(burstHead?.sources?.map((s) => s.durationMs)).toEqual([49_000, 3_700, 3_700]);
    // 可见正文 = 实质轮（concepts）的总结，不是最末的确认语
    expect(burst.find((r) => r.key === 'a2')?.wrap?.role).toBe('final');
    expect(burst.some((r) => r.key === 'a3')).toBe(false); // 确认语折进历史（收起不可见）
    expect(burst.some((r) => r.key === 'a4')).toBe(false);
    // 连续通知（其间无回复）不切出只有输入的空轮：两条通知同为一轮（来源取首条）
    const consecutive = [
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答'),
      N('n1', 'b'),
      N('n2', 'c'),
      msg('a2', 'assistant', '都收到了'),
    ];
    const consecutiveOut = deriveRenderItems(consecutive);
    expect(consecutiveOut.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'th1:actions',
      'th-implicit-n1',
      'a2',
      'th-implicit-n1:actions',
    ]);
    expect(headOf(consecutiveOut, 'th-implicit-n1')?.source?.name).toBe('b');
    // 流尾通知（续跑回复未落库）不切：留在上一轮（滤除后不可见，状态由面板承载）
    const pending = [
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '答'),
      N('n1', 'b'),
    ];
    const pendingOut = deriveRenderItems(pending);
    expect(pendingOut.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
    expect(
      pendingOut.filter((r) => r.kind === 'single' && r.item.kind === 'turn_head'),
    ).toHaveLength(1);
    // 失败通知的来源标注带 failed 态（状态头 ✗ 标红的依据）
    const failedOut = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '问'),
      msg('a1', 'assistant', '已派出'),
      msg('n1', 'user', '[sub-agent x (id-y) failed · run r] 通知'),
      msg('a2', 'assistant', '子代理失败了'),
    ]);
    expect(headOf(failedOut, 'th-implicit-n1')?.source).toEqual({ name: 'x', status: 'failed' });
    // 其后紧接显式轮次头的通知不切（归下一轮——见「多段切分」用例）
    const beforeHead = [
      head('th1'),
      msg('a1', 'assistant', '答'),
      N('n1', 'b'),
      head('th2'),
      msg('a2', 'assistant', '续'),
    ];
    expect(
      deriveRenderItems(beforeHead)
        .filter((r) => r.kind === 'single' && r.item.kind === 'turn_head')
        .map((r) => r.key),
    ).toEqual(['th1', 'th2']);
  });
});

describe('deriveRenderItems 子智能体行与状态轮询并入（参照 Ggn / k0·Rhn）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
  }
  /** 启动行（回执带子代理实例 id）。 */
  function launch(
    id: string,
    subId: string,
    status: 'running' | 'ok' = 'ok',
  ): Extract<UiItem, { kind: 'tool' }> {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: 'start_subagent',
      status,
      summary: '',
      args: JSON.stringify({ name: 'file-header-check', task: '查看报告开头几行' }),
      response: { id: subId, name: 'file-header-check', status: 'queued' },
    };
  }
  /** 状态轮询卡（args.id 指向子代理实例）。 */
  function poll(
    id: string,
    subId: string,
    status: 'running' | 'ok' = 'ok',
  ): Extract<UiItem, { kind: 'tool' }> {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: 'subagent_status',
      status,
      summary: '',
      args: JSON.stringify({ id: subId }),
      response: { id: subId, name: 'file-header-check', status: 'running' },
    };
  }

  it('start_subagent 派生独立 agent 行（不入摘要组），并打断其前后工具的相邻分组', () => {
    const items = [tool('x1', 'shell'), launch('s1', 'sa-1'), tool('x2', 'read_file')];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.kind)).toEqual(['single', 'agent', 'single']);
    const agent = out[1];
    if (agent?.kind !== 'agent') return expect.unreachable();
    expect(agent.item.id).toBe('s1');
    expect(agent.key).toBe('s1');
    expect(agent.polls).toEqual([]);
  });

  it('同段内的 subagent_status 并入其子代理的启动行（polls 时序），不再单独成行', () => {
    const items = [
      head('th1', 'running'),
      launch('s1', 'sa-1'),
      msg('a1', 'assistant', '已启动'),
      poll('c1', 'sa-1'),
      msg('a2', 'assistant', '运行中'),
      poll('c2', 'sa-1'),
    ];
    const out = deriveRenderItems(items);
    // 运行中轮次不出状态头行——首行即启动行；末尾是工作状态行（运行中不挂操作条）
    expect(out.map((r) => r.kind)).toEqual(['agent', 'single', 'single', 'working']);
    const agent = out[0];
    if (agent?.kind !== 'agent') return expect.unreachable();
    expect(agent.polls.map((c) => c.id)).toEqual(['c1', 'c2']);
    // 轮询卡不在主流
    expect(out.some((r) => r.kind === 'single' && r.item.id === 'c1')).toBe(false);
    // 流式增量追加同函数重算：在途轮询照并入
    const live = deriveRenderItems([...items, poll('c3', 'sa-1', 'running')]);
    const liveAgent = live[0];
    if (liveAgent?.kind !== 'agent') return expect.unreachable();
    expect(liveAgent.polls.map((c) => c.id)).toEqual(['c1', 'c2', 'c3']);
  });

  it('无同段启动行的轮询留在主流（会话族行，相邻成摘要组）', () => {
    // 早前轮次启动的子代理：本轮只有轮询
    const items = [head('th1', 'running'), poll('c1', 'sa-old'), poll('c2', 'sa-old')];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.kind)).toEqual(['toolGroup', 'working']);
    const group = out[0];
    if (group?.kind !== 'toolGroup') return expect.unreachable();
    expect(group.items.map((it) => it.id)).toEqual(['c1', 'c2']);
  });

  it('在途轮询（实时 tool_call_started 无参数、目标未知）并入本段唯一的启动行——不短暂单独成卡', () => {
    const inFlight: Extract<UiItem, { kind: 'tool' }> = {
      ...poll('c1', 'sa-1'),
      args: undefined,
      response: undefined,
      status: 'running',
    };
    const out = deriveRenderItems([launch('s1', 'sa-1'), inFlight]);
    expect(out.map((r) => r.kind)).toEqual(['agent']);
    const agent = out[0];
    if (agent?.kind !== 'agent') return expect.unreachable();
    expect(agent.polls.map((c) => c.id)).toEqual(['c1']);
  });

  it('多个启动行时目标未知的在途轮询不并（歧义——留主流，回执到达后重算即并）', () => {
    const inFlight: Extract<UiItem, { kind: 'tool' }> = {
      ...poll('c1', 'sa-1'),
      args: undefined,
      response: undefined,
      status: 'running',
    };
    const out = deriveRenderItems([launch('s1', 'sa-1'), launch('s2', 'sa-2'), inFlight]);
    expect(out.map((r) => r.kind)).toEqual(['agent', 'agent', 'single']);
  });
});

describe('deriveRenderItems 思考行与摘要组（参照 Vhn / Jhn / l2e 尾部运行组）', () => {
  function head(id: string, state: 'running' | 'done' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, ...(state === 'done' ? { durationMs: 45_000 } : {}) };
  }
  function reasoning(id: string, streaming = false): UiItem {
    return { kind: 'reasoning', id, text: '想一想', streaming, durationMs: 3000 };
  }

  it('思考行与相邻可归类工具行连成一组；单独一条思考行是 single 行', () => {
    const grouped = deriveRenderItems([reasoning('r1'), tool('t1', 'read_file')]);
    expect(grouped[0]?.kind).toBe('toolGroup');
    expect(grouped).toHaveLength(1);
    const alone = deriveRenderItems([reasoning('r1')]);
    expect(alone[0]?.kind).toBe('single');
  });

  it('未识别工具 / MCP 无归类族：不入组且打断相邻分组（参照 A0 返回 null）', () => {
    const items = [tool('t1', 'shell'), tool('t2', 'mcp__fs__list'), tool('t3', 'read_file')];
    const out = deriveRenderItems(items);
    expect(out.map((r) => r.kind)).toEqual(['single', 'single', 'single']);
  });

  it('运行中轮次的尾部摘要组标 live（收起态组头镜像活动行）；非尾部组不标', () => {
    const items = [
      head('th1', 'running'),
      tool('t1', 'read_file'),
      tool('t2', 'shell'),
      msg('a1', 'assistant', '中间正文'),
      reasoning('r1', true),
      tool('t3', 'read_file'),
      tool('t4', 'grep_files'),
    ];
    const out = deriveRenderItems(items);
    const groups = out.filter((r) => r.kind === 'toolGroup');
    expect(groups).toHaveLength(2);
    expect(groups[0]?.kind === 'toolGroup' ? groups[0].live : null).toBeUndefined();
    expect(groups[1]?.kind === 'toolGroup' ? groups[1].live : true).toBe(true);
    // 工作状态行不是内容行——尾部组取其前最后一个内容行；运行中无操作条
    expect(out.slice(-1).map((r) => r.kind)).toEqual(['working']);
    expect(out.some((r) => r.kind === 'turnActions')).toBe(false);
  });

  it('已完成轮次的尾部组不标 live', () => {
    const items = [head('th1', 'done'), tool('t1', 'read_file'), tool('t2', 'shell')];
    const out = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    const group = out.find((r) => r.kind === 'toolGroup');
    expect(group?.kind === 'toolGroup' ? group.live : null).toBeUndefined();
  });

  it('显示思考过程关闭（参照 k0 + lze）：每轮只留首条思考行，滤在成组之前——工具行不被拆散', () => {
    const items: UiItem[] = [
      head('th1'),
      msg('u1', 'user', '问'),
      reasoning('r1'),
      tool('t1', 'read_file'),
      reasoning('r2'),
      tool('t2', 'shell'),
      msg('a1', 'assistant', '答'),
      head('th2'),
      msg('u2', 'user', '再问'),
      reasoning('r3'),
      tool('t3', 'grep_files'),
      msg('a2', 'assistant', '再答'),
    ];
    const expanded = { expandedSegs: new Set(['th1', 'th2']) };
    // 展开态历史收进内嵌块——断言递归进块
    const reasoningIds = (out: ReturnType<typeof deriveRenderItems>): string[] =>
      out.flatMap((r) =>
        r.kind === 'turnBlock'
          ? reasoningIds(r.rows)
          : r.kind === 'toolGroup'
            ? r.items.filter((i) => i.kind === 'reasoning').map((i) => i.id)
            : r.kind === 'single' && r.item.kind === 'reasoning'
              ? [r.item.id]
              : [],
      );
    const groupsOf = (out: ReturnType<typeof deriveRenderItems>): string[][] =>
      out.flatMap((r) =>
        r.kind === 'turnBlock'
          ? groupsOf(r.rows)
          : r.kind === 'toolGroup'
            ? [r.items.map((i) => i.id)]
            : [],
      );
    const off = deriveRenderItems(items, { ...expanded, showReasoning: false });
    expect(reasoningIds(off)).toEqual(['r1', 'r3']);
    // 抽走 r2 后 t1/t2 仍相邻成一组（每轮一组，不是碎成多组）
    expect(groupsOf(off)).toEqual([
      ['r1', 't1', 't2'],
      ['r3', 't3'],
    ]);
    // 缺省（开关开）：全量思考行
    expect(reasoningIds(deriveRenderItems(items, expanded))).toEqual(['r1', 'r2', 'r3']);
  });
});

describe('deriveRenderItems 产物/带图工具行折叠豁免（item 282 A-4：全部产物恒显）', () => {
  function head(id: string, state: 'done' | 'running' = 'done'): UiItem {
    return { kind: 'turn_head', id, state, durationMs: 45_000 };
  }
  const B64 = 'A'.repeat(200);
  function imgArtifact(id: string): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'vision-crop-1.png',
      mime: 'image/png',
      size: 2048,
      fileId: 'file-1',
    };
  }
  function mdArtifact(id: string): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'report.md',
      mime: 'text/markdown',
      size: 300,
      fileId: 'file-2',
    };
  }
  function pdfArtifact(id: string): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'report.pdf',
      mime: 'application/pdf',
      size: 900,
      fileId: 'file-4',
    };
  }
  function codeArtifact(id: string): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'main.rs',
      mime: 'text/x-rust',
      size: 120,
      fileId: 'file-5',
    };
  }
  function bareArtifact(id: string): UiItem {
    // 旧事件形态：mime 缺席
    return {
      kind: 'artifact',
      id,
      objectKey: 'uploads/t1/u1/out.bin',
      digest: 'd'.repeat(64),
    };
  }
  function shotTool(id: string): UiItem {
    return {
      kind: 'tool',
      id,
      callId: id,
      tool: 'screenshot',
      status: 'ok',
      summary: '',
      response: { mimeType: 'image/png', width: 8, height: 8, base64: B64 },
    };
  }
  function visionTool(id: string): UiItem {
    return {
      kind: 'tool',
      id,
      callId: id,
      tool: 'vision_crop',
      status: 'ok',
      summary: '',
      response: { fileId: 'file-3', filename: 'vision-crop-2.png', mime: 'image/png', size: 9 },
    };
  }
  function shellTool(id: string): UiItem {
    return {
      kind: 'tool',
      id,
      callId: id,
      tool: 'shell',
      status: 'ok',
      summary: '',
      response: { exitCode: 0, stdout: 'ok' },
    };
  }

  it('完成轮不展开：全部产物（图片/非图）恒显（history 落位）；≥2 产物轮次末尾挂产物条', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '裁一张图'),
      imgArtifact('art-img'),
      mdArtifact('art-md'),
      msg('a1', 'assistant', '处理完成'),
    ];
    const collapsed = deriveRenderItems(items);
    // 收起态只留：用户行、状态头、图片/非图产物卡、最终正文、产物条、操作条
    expect(collapsed.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'art-img',
      'art-md',
      'a1',
      'th1:artifacts',
      'th1:actions',
    ]);
    const artImg = collapsed.find((r) => r.key === 'art-img');
    expect(artImg?.kind).toBe('single');
    expect(artImg?.wrap).toMatchObject({ role: 'history', segKey: 'th1' });
    const artMd = collapsed.find((r) => r.key === 'art-md');
    expect(artMd?.kind).toBe('single');
    expect(artMd?.wrap).toMatchObject({ role: 'history', segKey: 'th1' });
    // 产物条：聚合本轮 2 个产物，落在最终正文之后、操作条之前
    const bar = collapsed.find((r) => r.kind === 'turnArtifacts');
    expect(bar?.kind).toBe('turnArtifacts');
    if (bar?.kind === 'turnArtifacts') {
      expect(bar.items.map((it) => it.id)).toEqual(['art-img', 'art-md']);
    }
    expect(bar?.wrap).toMatchObject({ role: 'final', segKey: 'th1' });
    // 状态头仍可折叠（历史非空）
    expect(collapsed.find((r) => r.key === 'th1')?.wrap?.collapsible).toBe(true);
    // 展开态：产物卡在整体块内同样只出现一次（展开/收起同源不重复）；产物条仍在
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    const block = expanded.find((r) => r.kind === 'turnBlock');
    expect(block?.kind).toBe('turnBlock');
    if (block?.kind === 'turnBlock') {
      expect(block.rows.map((r) => r.key)).toEqual(['art-img', 'art-md']);
    }
    expect(expanded.filter((r) => r.key === 'art-img')).toHaveLength(0);
    expect(expanded.filter((r) => r.kind === 'turnArtifacts')).toHaveLength(1);
    expect(expanded.map((r) => r.key)).toEqual([
      'u1',
      'th1:open',
      'a1',
      'th1:artifacts',
      'th1:actions',
    ]);
  });

  it('实时 ArtifactCreated 晚于最终正文（after 区竞态）：产物卡与产物条均恒显', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '做图'),
      msg('a1', 'assistant', '已生成'),
      imgArtifact('art-late'),
      mdArtifact('art-md-late'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      'a1',
      'art-late',
      'art-md-late',
      'th1:artifacts',
      'th1:actions',
    ]);
    expect(collapsed.find((r) => r.key === 'art-late')?.wrap).toMatchObject({
      role: 'history',
      segKey: 'th1',
    });
    expect(collapsed.find((r) => r.key === 'art-md-late')?.wrap).toMatchObject({
      role: 'history',
      segKey: 'th1',
    });
    // after 区产物同样计入产物条
    const bar = collapsed.find((r) => r.kind === 'turnArtifacts');
    if (bar?.kind === 'turnArtifacts') {
      expect(bar.items.map((it) => it.id)).toEqual(['art-late', 'art-md-late']);
    }
  });

  it('带图工具行恒显（screenshot 内联 / vision 产物 fileId），非图工具仍折叠；无产物不挂条', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '截图并裁剪'),
      shotTool('t-shot'),
      visionTool('t-vision'),
      shellTool('t-shell'),
      msg('a1', 'assistant', '完成'),
    ];
    const collapsed = deriveRenderItems(items);
    expect(collapsed.map((r) => r.key)).toEqual([
      'u1',
      'th1',
      't-shot',
      't-vision',
      'a1',
      'th1:actions',
    ]);
    expect(collapsed.find((r) => r.key === 't-shot')?.wrap?.role).toBe('history');
    expect(collapsed.find((r) => r.key === 't-vision')?.wrap?.role).toBe('history');
    expect(collapsed.some((r) => r.kind === 'turnArtifacts')).toBe(false);
    // 展开态：非图工具回到块内（同源不重复）
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    const block = expanded.find((r) => r.kind === 'turnBlock');
    if (block?.kind === 'turnBlock') {
      expect(block.rows.map((r) => r.key)).toEqual(['t-shot', 't-vision', 't-shell']);
    }
  });

  it('单产物 turn 不挂产物条：图片/非图产物卡行内恒显（避免重复）', () => {
    const imgOnly = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '裁一张图'),
      imgArtifact('art-img'),
      msg('a1', 'assistant', '完成'),
    ]);
    expect(imgOnly.some((r) => r.kind === 'turnArtifacts')).toBe(false);
    expect(imgOnly.some((r) => r.key === 'art-img')).toBe(true);
    const mdOnly = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '写报告'),
      mdArtifact('art-md'),
      msg('a1', 'assistant', '完成'),
    ]);
    expect(mdOnly.some((r) => r.kind === 'turnArtifacts')).toBe(false);
    expect(mdOnly.some((r) => r.key === 'art-md')).toBe(true);
  });

  it('产物条只聚合本轮产物（跨轮不混入）；运行中挂在 working 行之前且不破坏尾部组 live', () => {
    const twoTurns = deriveRenderItems([
      head('th1'),
      msg('u1', 'user', '第一轮'),
      mdArtifact('art-1'),
      msg('a1', 'assistant', '第一轮完成'),
      head('th2'),
      msg('u2', 'user', '第二轮'),
      imgArtifact('art-2'),
      pdfArtifact('art-3'),
      msg('a2', 'assistant', '第二轮完成'),
    ]);
    const bars = twoTurns.filter((r) => r.kind === 'turnArtifacts');
    expect(bars).toHaveLength(1);
    if (bars[0]?.kind === 'turnArtifacts') {
      expect(bars[0].key).toBe('th2:artifacts');
      expect(bars[0].items.map((it) => it.id)).toEqual(['art-2', 'art-3']);
    }
    // 运行中：产物条在 working 行之前；尾部摘要组仍取真实内容行标 live
    const running = deriveRenderItems([
      head('th1', 'running'),
      msg('u1', 'user', '边跑边产'),
      imgArtifact('art-r1'),
      mdArtifact('art-r2'),
      shellTool('t-1'),
      shellTool('t-2'),
    ]);
    expect(running.map((r) => r.key)).toEqual([
      'u1',
      'art-r1',
      'art-r2',
      't-1',
      'th1:artifacts',
      'th1-working',
    ]);
    const group = running.find((r) => r.kind === 'toolGroup');
    expect(group?.kind === 'toolGroup' ? group.live : undefined).toBe(true);
    expect(running.find((r) => r.key === 'th1:artifacts')?.wrap?.role).toBe('final');
    expect(running.find((r) => r.key === 'th1-working')?.wrap?.gap).toBe('slot');
  });

  it('isAlwaysVisibleRow 谓词：任意 mime 产物与带图工具行命中，非产物工具行不命中', () => {
    const single = (item: UiItem) => ({ kind: 'single' as const, item, key: item.id });
    expect(isAlwaysVisibleRow(single(imgArtifact('a')))).toBe(true);
    expect(isAlwaysVisibleRow(single(mdArtifact('a')))).toBe(true);
    expect(isAlwaysVisibleRow(single(pdfArtifact('a')))).toBe(true);
    expect(isAlwaysVisibleRow(single(codeArtifact('a')))).toBe(true);
    expect(isAlwaysVisibleRow(single(bareArtifact('a')))).toBe(true);
    expect(isAlwaysVisibleRow(single(shotTool('t')))).toBe(true);
    expect(isAlwaysVisibleRow(single(visionTool('t')))).toBe(true);
    expect(isAlwaysVisibleRow(single(shellTool('t')))).toBe(false);
    expect(isAlwaysVisibleRow(single(head('th')))).toBe(false);
    expect(isAlwaysVisibleRow(single(msg('u', 'user', 'x')))).toBe(false);
    // 非 single 行（组/块/操作条/产物条）不命中
    expect(
      isAlwaysVisibleRow({
        kind: 'toolGroup',
        key: 'g',
        items: [shellTool('t1'), shellTool('t2')] as never,
      }),
    ).toBe(false);
    expect(
      isAlwaysVisibleRow({
        kind: 'turnArtifacts',
        key: 'b',
        items: [imgArtifact('a1'), mdArtifact('a2')] as never,
      }),
    ).toBe(false);
  });

  /** 过程产物夹具（item 331 P-A：origin=workspace 3 / framework 4——write_file
   *  产物桥抄送/框架桥面）。 */
  function processArtifact(id: string, origin: 3 | 4): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: origin === 3 ? 'analyze.py' : 'bridge-out.txt',
      mime: 'text/x-python',
      size: 10,
      fileId: `file-${id}`,
      origin,
    };
  }
  /** 带显式 origin 的通用产物夹具（origin 数值契约对齐 attachments ORIGIN_*）。 */
  function originArtifact(id: string, origin: number): UiItem {
    return {
      kind: 'artifact',
      id,
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'vision-crop-1.png',
      mime: 'image/png',
      size: 2048,
      fileId: `file-${id}`,
      origin,
    };
  }

  it('item 331 P-A：isAlwaysVisibleRow 对过程产物（origin=workspace 3/framework 4）不命中——恒显口径的过程例外；vision/存量/0 兜底照旧恒显', () => {
    const single = (item: UiItem) => ({ kind: 'single' as const, item, key: item.id });
    expect(isAlwaysVisibleRow(single(processArtifact('p3', 3)))).toBe(false);
    expect(isAlwaysVisibleRow(single(processArtifact('p4', 4)))).toBe(false);
    // vision 编辑产物（2）=交付物照旧恒显；显式 0 与缺席（存量行）=D-329-5 兜底全量
    expect(isAlwaysVisibleRow(single(originArtifact('v2', 2)))).toBe(true);
    expect(isAlwaysVisibleRow(single(originArtifact('z0', 0)))).toBe(true);
    expect(isAlwaysVisibleRow(single(mdArtifact('legacy')))).toBe(true);
    expect(isAlwaysVisibleRow(single(originArtifact('u1o', 1)))).toBe(true);
  });

  it('item 331 P-A：过程产物不进恒显区——完成轮收起态不外露，点开「已工作」即见（下载保留）', () => {
    const items = [
      head('th1'),
      msg('u1', 'user', '跑个脚本'),
      processArtifact('proc-1', 3),
      processArtifact('proc-2', 4),
      msg('a1', 'assistant', '处理完成'),
    ];
    const collapsed = deriveRenderItems(items);
    // 收起态：过程卡与产物条均不外露（origin 例外——B5「任意 mime 恒显」的过程口径）
    expect(collapsed.map((r) => r.key)).toEqual(['u1', 'th1', 'a1', 'th1:actions']);
    // 展开态：过程卡在整体块历史区行内可见（compact 卡形态不变）
    const expanded = deriveRenderItems(items, { expandedSegs: new Set(['th1']) });
    const block = expanded.find((r) => r.kind === 'turnBlock');
    expect(block?.kind).toBe('turnBlock');
    if (block?.kind === 'turnBlock') {
      expect(block.rows.map((r) => r.key)).toEqual(['proc-1', 'proc-2']);
    }
    expect(expanded.some((r) => r.kind === 'turnArtifacts')).toBe(false);
  });

  it('item 331 P-A：turn 产物条只收交付面——双过程不挂条；过程+交付混合按交付计数；双 vision 照旧；存量行兜底全量', () => {
    const turn = (th: string, u: string, arts: UiItem[], a: string): UiItem[] => [
      head(th),
      msg(u, 'user', '做点事'),
      ...arts,
      msg(a, 'assistant', 'done'),
    ];
    // 双过程产物（3/4）：收集面过滤 → <2 不挂条
    expect(
      deriveRenderItems(turn('th1', 'u1', [processArtifact('p1', 3), processArtifact('p2', 4)], 'a1')).some(
        (r) => r.kind === 'turnArtifacts',
      ),
    ).toBe(false);
    // 过程+交付混合：只按交付计数（1 < 2 不挂条——owner 点名的条噪声同步消失）
    expect(
      deriveRenderItems(turn('th2', 'u2', [processArtifact('p3', 3), imgArtifact('d1')], 'a2')).some(
        (r) => r.kind === 'turnArtifacts',
      ),
    ).toBe(false);
    // 双 vision 交付物：照旧挂条
    expect(
      deriveRenderItems(turn('th3', 'u3', [imgArtifact('d2'), imgArtifact('d3')], 'a3')).some(
        (r) => r.kind === 'turnArtifacts',
      ),
    ).toBe(true);
    // 存量行（origin 缺席）×2：D-329-5 现行为兜底全量 → 照旧挂条
    expect(
      deriveRenderItems(turn('th4', 'u4', [mdArtifact('l1'), mdArtifact('l2')], 'a4')).some(
        (r) => r.kind === 'turnArtifacts',
      ),
    ).toBe(true);
  });

  it('F4-a 运行中且无最终正文（hasFinal=false）：产物条仍落位在 working 行之前', () => {
    const out = deriveRenderItems([
      head('th1', 'running'),
      msg('u1', 'user', '边跑边产两份'),
      imgArtifact('art-1'),
      mdArtifact('art-2'),
    ]);
    // 无最终正文：产物行不进折叠块（运行中全量平铺），产物条仍挂在段尾 working 之前
    expect(out.map((r) => r.key)).toEqual(['u1', 'art-1', 'art-2', 'th1:artifacts', 'th1-working']);
    const bar = out.find((r) => r.kind === 'turnArtifacts');
    expect(bar?.kind).toBe('turnArtifacts');
    if (bar?.kind === 'turnArtifacts') {
      expect(bar.items.map((it) => it.id)).toEqual(['art-1', 'art-2']);
    }
    expect(bar?.wrap).toMatchObject({ segKey: 'th1', role: 'final', gap: 'text', last: false });
    expect(out.find((r) => r.key === 'th1-working')?.wrap).toMatchObject({
      role: 'final',
      gap: 'slot',
      last: true,
    });
  });

  it('F4-b 展开态：after 区产物条位于 after 行之后（聚合含 before/after 两区产物）', () => {
    const out = deriveRenderItems(
      [
        head('th1'),
        msg('u1', 'user', '改两份'),
        imgArtifact('art-before'),
        msg('a1', 'assistant', '最终正文'),
        mdArtifact('art-after'),
      ],
      { expandedSegs: new Set(['th1']) },
    );
    expect(out.map((r) => r.key)).toEqual([
      'u1',
      'th1:open',
      'a1',
      'art-after',
      'th1:artifacts',
      'th1:actions',
    ]);
    // before 区产物在整体块内；after 区产物在最终正文之后、产物条之前
    const block = out.find((r) => r.kind === 'turnBlock');
    if (block?.kind === 'turnBlock') {
      expect(block.rows.map((r) => r.key)).toEqual(['art-before']);
    }
    const afterRow = out.find((r) => r.key === 'art-after');
    expect(afterRow?.wrap).toMatchObject({ role: 'history', segKey: 'th1' });
    const bar = out.find((r) => r.kind === 'turnArtifacts');
    expect(bar?.wrap).toMatchObject({ role: 'final', segKey: 'th1' });
    if (bar?.kind === 'turnArtifacts') {
      expect(bar.items.map((it) => it.id)).toEqual(['art-before', 'art-after']);
    }
    const keys = out.map((r) => r.key);
    expect(keys.indexOf('th1:artifacts')).toBeGreaterThan(keys.indexOf('art-after'));
    expect(keys.indexOf('th1:artifacts')).toBeLessThan(keys.indexOf('th1:actions'));
  });

  it('F4-c 无显式 turn_head 的隐式轮（子会话面板路径）：产物条挂在隐式头下', () => {
    const out = deriveRenderItems([
      msg('u1', 'user', '生成文件'),
      mdArtifact('art-a'),
      imgArtifact('art-b'),
      msg('a1', 'assistant', '完成'),
    ]);
    expect(out.map((r) => r.key)).toEqual([
      'u1',
      'th-implicit-u1',
      'art-a',
      'art-b',
      'a1',
      'th-implicit-u1:artifacts',
      'th-implicit-u1:actions',
    ]);
    const bar = out.find((r) => r.kind === 'turnArtifacts');
    expect(bar?.wrap).toMatchObject({ segKey: 'th-implicit-u1', role: 'final' });
    if (bar?.kind === 'turnArtifacts') {
      expect(bar.items.map((it) => it.id)).toEqual(['art-a', 'art-b']);
    }
  });

  it('F4-d 连续子代理通知轮归组（mergeNoticeBursts）：跨轮产物聚合为一条产物条', () => {
    const out = deriveRenderItems([
      msg('n1', 'user', '[sub-agent a (id-1) completed · run r1] 报告一'),
      imgArtifact('art-a'),
      msg('a1', 'assistant', '回复一'),
      msg('n2', 'user', '[sub-agent b (id-2) completed · run r2] 报告二'),
      mdArtifact('art-b'),
      msg('a2', 'assistant', '回复二'),
    ]);
    // 两条通知轮并入同一归组轮：来源两条、产物条仅一条且聚合两轮产物
    expect(out.map((r) => r.key)).toEqual([
      'th-implicit-n1',
      'art-a',
      'art-b',
      'a2',
      'th-implicit-n1:artifacts',
      'th-implicit-n1:actions',
    ]);
    const bars = out.filter((r) => r.kind === 'turnArtifacts');
    expect(bars).toHaveLength(1);
    if (bars[0]?.kind === 'turnArtifacts') {
      expect(bars[0].key).toBe('th-implicit-n1:artifacts');
      expect(bars[0].items.map((it) => it.id)).toEqual(['art-a', 'art-b']);
    }
    const mergedHead = out.find((r) => r.key === 'th-implicit-n1');
    expect(
      mergedHead?.kind === 'single' && mergedHead.item.kind === 'turn_head'
        ? mergedHead.item.sources?.map((s) => s.name)
        : null,
    ).toEqual(['a', 'b']);
  });
});

// ── item 337 D-6 轮次头「子任务运行中」派生态（纯呈现——落库/事件面零触碰）──
describe('deriveRenderItems D-6 轮次头 awaiting_subagents 派生', () => {
  const headDone = (id: string): UiItem => ({
    kind: 'turn_head',
    id,
    state: 'done',
    durationMs: 45_000,
  });
  /** start_subagent 卡（回执 response.id = 派发子代理实例 id——launchedSubagentIdOf 锚） */
  const launchCard = (id: string, callId: string, subId: string): UiItem => ({
    kind: 'tool',
    id,
    callId,
    tool: 'start_subagent',
    status: 'ok',
    summary: '',
    response: { id: subId },
  });
  const headRowState = (rows: ReturnType<typeof deriveRenderItems>): string | null => {
    const head = rows.find((r) => r.kind === 'single' && r.item.kind === 'turn_head');
    return head?.kind === 'single' && head.item.kind === 'turn_head' ? head.item.state : null;
  };

  it('段内派发子代理非终态：done 头升级 awaiting_subagents（父 run 已结束子任务未收口）', () => {
    const items = [
      msg('u1', 'user', '调研一下'),
      headDone('th1'),
      launchCard('t1', 'c1', 'sa-1'),
      msg('a1', 'assistant', '已派出子代理，完成后汇报'),
    ];
    // 停靠审批（waitingForHuman）与运行中（running）都是非终态——呈现不静默
    for (const status of ['waitingForHuman', 'running', 'queued', 'parked']) {
      const out = deriveRenderItems(items, { subagentStatuses: { 'sa-1': status } });
      expect(headRowState(out)).toBe('awaiting_subagents');
    }
  });

  it('快照终态/缺席：头保持 done（「已工作」不误显）；子任务收敛后派生自动回落', () => {
    const items = [
      msg('u1', 'user', '调研一下'),
      headDone('th1'),
      launchCard('t1', 'c1', 'sa-1'),
      msg('a1', 'assistant', '已派出子代理'),
    ];
    const terminalCases: Record<string, string>[] = [
      { 'sa-1': 'completed' },
      { 'sa-1': 'failed' },
      { 'sa-1': 'cancelled' },
      {}, // 快照无对应条目（Q4 口径：缺席按终态）
    ];
    for (const statuses of terminalCases) {
      expect(headRowState(deriveRenderItems(items, { subagentStatuses: statuses }))).toBe('done');
    }
  });

  it('无派发卡的段不派生；未注入 subagentStatuses（分屏面板等）零影响', () => {
    const plain = [msg('u1', 'user', '你好'), headDone('th1'), msg('a1', 'assistant', '回复')];
    expect(headRowState(deriveRenderItems(plain, { subagentStatuses: {} }))).toBe('done');
    const withLaunch = [
      msg('u1', 'user', '调研一下'),
      headDone('th1'),
      launchCard('t1', 'c1', 'sa-1'),
    ];
    // 缺席注入不派生（opts 无 subagentStatuses）
    expect(headRowState(deriveRenderItems(withLaunch))).toBe('done');
    // running 头不参与派生且不落头行（运行中轮次无状态头行——working 行承载，
    // Z3 既有形态），headRowState 为 null
    const live = withLaunch.map((it) =>
      it.kind === 'turn_head' ? { ...it, state: 'running' as const, durationMs: undefined } : it,
    );
    expect(headRowState(deriveRenderItems(live, { subagentStatuses: { 'sa-1': 'running' } }))).toBe(
      null,
    );
  });
});
