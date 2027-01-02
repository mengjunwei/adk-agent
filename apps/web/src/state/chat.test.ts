// 聊天状态机 reducer 与历史回放映射的纯函数测试。
import { describe, expect, it } from 'vitest';
import {
  applySseEvent,
  chatReducer,
  replayToItems,
  RUN_HELD_REASON,
  stripGoalCompletePrefix,
  stripGoalProtocolPrefix,
  stripGoalVerdictPrefix,
  stripUnattendedDirective,
  type ChatState,
  type UiItem,
} from '@/state/chat';
import type { EventDto, JsonValue, SseEvent, SubagentSnapshot } from '@/api/types';
import { deriveRenderItems } from '@/utils/chatFlow';

const empty: ChatState = {
  items: [],
  running: false,
  loaded: false,
  loadFailed: false,
  activeRunId: null,
  usage: null,
  pendingApproval: null,
  steerNote: null,
  goal: null,
  boardNotice: null,
  subagents: {},
};

/** SubagentSnapshot 夹具（wire v4 生成物：七态 status 为 camelCase 串）。 */
function snapSubagent(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'running',
    mode: 'fresh',
    sessionId: 'subagent-sa-1',
    parentSessionId: 'p-1',
    depth: 1,
    runs: 1,
    task: '调查依赖问题',
    resultPreview: null,
    errorPreview: null,
    toolCount: null,
    currentTool: null,
    diffStats: null,
    notifyParent: true,
    createdAt: '2026-12-06T00:00:00Z',
    updatedAt: '2026-12-06T00:00:00Z',
    ...overrides,
  };
}

describe('applySseEvent', () => {
  it('run_started 记录 activeRunId，终态事件清空', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    expect(s.activeRunId).toBe('r-1');
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.activeRunId).toBeNull();
  });

  it('text_delta 追加到同一条流式 assistant 消息', () => {
    let s = empty;
    s = applySseEvent(s, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'text_delta', delta: '你' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '好' } as SseEvent);
    // run_started 开轮次头（Z3）+ 聚合 message
    expect(s.items.length).toBe(2);
    expect(s.items[0]?.kind).toBe('turn_head');
    const first = s.items[1];
    expect(first?.kind).toBe('message');
    if (first?.kind === 'message') {
      expect(first.role).toBe('assistant');
      expect(first.text).toBe('你好');
      expect(first.streaming).toBe(true);
    }
    expect(s.running).toBe(true);
  });

  it('thinking_delta 落独立思考行并累积（对齐参照实现 reasoning 行）', () => {
    let s = applySseEvent(empty, { type: 'thinking_delta', delta: '思考' } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '中' } as SseEvent);
    expect(s.items.length).toBe(1);
    const row = s.items[0];
    expect(row?.kind).toBe('reasoning');
    if (row?.kind === 'reasoning') {
      expect(row.text).toBe('思考中');
      expect(row.streaming).toBe(true);
      // 起点（时长计量）在首增量时刻落定
      expect(row.startedAt).toBeTypeOf('number');
    }
  });

  it('思考 → 正文：思考行落定（时长定格），正文另起一行（参照行序 reasoning → assistantText）', () => {
    let s = applySseEvent(empty, { type: 'thinking_delta', delta: '一轮思考' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '正文' } as SseEvent);
    // 同一正文段续流：追加到同一行
    s = applySseEvent(s, { type: 'text_delta', delta: '续写' } as SseEvent);
    expect(s.items.length).toBe(2);
    const reasoning = s.items[0];
    const msg = s.items[1];
    if (reasoning?.kind === 'reasoning') {
      expect(reasoning.streaming).toBe(false);
      expect(reasoning.durationMs).toBeTypeOf('number');
    }
    if (msg?.kind === 'message') {
      // 流式 delta 同轮连拼（增量语义无分隔）
      expect(msg.text).toBe('正文续写');
      expect(msg.streaming).toBe(true);
    }
  });

  it('正文 → 思考 → 正文 交错：各段各成一行（参照实现行序，不并入同一行——实时与回放同形）', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '第一段' } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '交错思考' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '第二段' } as SseEvent);
    expect(s.items.length).toBe(3);
    const first = s.items[0];
    const middle = s.items[1];
    const last = s.items[2];
    // 思考块开始 = 前一正文段结束（落定，不再挂 typing 光标）
    if (first?.kind === 'message') {
      expect(first.text).toBe('第一段');
      expect(first.streaming).toBe(false);
    }
    if (middle?.kind === 'reasoning') {
      expect(middle.text).toBe('交错思考');
      expect(middle.streaming).toBe(false);
    }
    if (last?.kind === 'message') {
      expect(last.text).toBe('第二段');
      expect(last.streaming).toBe(true);
    }
  });

  it('tool_call_started 落定带正文 item 后，下一轮 thinking 新建独立行（轮次边界）', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '首轮正文' } as SseEvent);
    s = applySseEvent(s, {
      type: 'tool_call_started',
      callId: 'c-1',
      tool: 'get_context_remaining',
    } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '次轮思考' } as SseEvent);
    // 工具隔断轮次：首轮正文已落定（streaming=false），次轮思考是新的独立思考行
    expect(s.items.length).toBe(3);
    const first = s.items[0];
    const third = s.items[2];
    if (first?.kind === 'message') expect(first.streaming).toBe(false);
    if (third?.kind === 'reasoning') {
      expect(third.text).toBe('次轮思考');
      expect(third.streaming).toBe(true);
    }
  });

  it('run_finished 落定收口：在途思考行与流式正文行各自落定（思考是独立行，不并入正文）', () => {
    let s = applySseEvent(empty, {
      type: 'tool_call_started',
      callId: 'c-0',
      tool: 'shell',
    } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '轮末思考' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '正文' } as SseEvent);
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' } as SseEvent);
    // 工具卡 + 思考行 + 正文行——思考行持久留在时间线里
    expect(s.items.length).toBe(3);
    const reasoning = s.items[1];
    const msg = s.items[2];
    if (reasoning?.kind === 'reasoning') {
      expect(reasoning.text).toBe('轮末思考');
      expect(reasoning.streaming).toBe(false);
      expect(reasoning.durationMs).toBeTypeOf('number');
    }
    if (msg?.kind === 'message') {
      expect(msg.text).toBe('正文');
      expect(msg.streaming).toBe(false);
    }
  });

  it('tool_call_started 落定已带正文的 streaming message（正文流结束工具接管——typing 假活动终结）', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '方案正文' } as SseEvent);
    s = applySseEvent(s, {
      type: 'tool_call_started',
      callId: 'c-1',
      tool: 'read_thread',
    } as SseEvent);
    const msgItem = s.items[0];
    if (msgItem?.kind === 'message') expect(msgItem.streaming).toBe(false);
    const toolItem = s.items[1];
    expect(toolItem?.kind).toBe('tool');
  });

  // 现状对齐：wire 生成物 context_usage 的 used/window 为 bigint（非 brief 假定的 number）；
  // Task 8 起归一点在 reducer——Number() 转 number 后入 UI 状态，UsageBar 直接消费
  it('context_usage 记录 usage（bigint 归一 number），run_finished 收敛流式标记与 running', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '答' } as SseEvent);
    s = applySseEvent(s, { type: 'context_usage', used: 120n, window: 200000n, breakdown: [] });
    expect(s.usage).toEqual({ used: 120, window: 200000, breakdown: [] });
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.running).toBe(false);
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.streaming).toBe(false);
  });

  it('context_usage 七桶分解归一入状态（bigint→number），breakdown 缺席恒为数组', () => {
    // 容量面板分项行数据源：chars bigint 归一、空数组 = 未测量（只显总量条）
    const withBd = [
      { source: 'messages', chars: 42000n },
      { source: 'system_prompt', chars: 6800n },
    ];
    let s = applySseEvent(empty, {
      type: 'context_usage',
      used: 120n,
      window: 200000n,
      breakdown: withBd,
    });
    expect(s.usage?.breakdown).toEqual([
      { source: 'messages', chars: 42000 },
      { source: 'system_prompt', chars: 6800 },
    ]);
    // 未测量形态：breakdown 空数组恒存（组件据此降级总量条）
    s = applySseEvent(s, { type: 'context_usage', used: 200n, window: 200000n, breakdown: [] });
    expect(s.usage?.breakdown).toEqual([]);
  });

  it('tool_call_finished response 原值入 tool item（实时态结构化渲染——diff/exit 码数据源）', () => {
    let s = applySseEvent(empty, {
      type: 'tool_call_started',
      callId: 'call-r1',
      tool: 'write_file',
    } as SseEvent);
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-r1',
      tool: 'write_file',
      isError: false,
      summary: '{"bytes":1289,"diff":"@@ -0,0 +1,38 @@"}',
      response: { bytes: 1289, diff: '@@ -0,0 +1,38 @@' },
    } as SseEvent);
    const tool = s.items[0];
    expect(tool?.kind).toBe('tool');
    if (tool?.kind === 'tool') {
      expect(tool.status).toBe('ok');
      expect(tool.response).toEqual({ bytes: 1289, diff: '@@ -0,0 +1,38 @@' });
    }
  });

  it('approval_requested 挂起审批卡（存 callId 寻址键），审批完成后清除', () => {
    // 终审 F1：事件携带 functionCallId（审批寻址统一键），reducer 存为 callId
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-9',
      tool: 'shell',
      preview: 'rm -rf /tmp/x 需确认',
    } as SseEvent);
    expect(s.pendingApproval?.runId).toBe('r-1');
    expect(s.pendingApproval?.callId).toBe('call-9');
    expect(s.pendingApproval?.preview).toBe('rm -rf /tmp/x 需确认');
    // 生命周期单卡化：事件同步落 held 相位卡（plain text preview 非命令段——command 空）
    const card = s.items[s.items.length - 1];
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('held');
      expect(card.command).toBe('');
      expect(card.args).toBe('rm -rf /tmp/x 需确认');
    }
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.pendingApproval).toBeNull();
  });

  it('approval_done 带 callId 只消本决定：恢复轮兄弟重新挂起的新 pendingApproval 不被误杀', () => {
    // 多审批灰死连带根修：决定提交后的消账若无条件清空，恢复轮重派期间兄弟
    // 调用重新挂起（新 approval_requested 覆写 pendingApproval）会被旧决定的
    // 消账误杀——新挂起卡丢失实时 pending 态（回填前灰一帧，runEnd 回填才恢复）
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-9',
      tool: 'shell',
      preview: 'cmd-9',
    } as SseEvent);
    expect(s.pendingApproval?.callId).toBe('call-9');
    // 恢复轮重派：兄弟调用重新挂起（pendingApproval 已被新调用覆写）
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-2',
      functionCallId: 'call-3',
      tool: 'shell',
      preview: 'cmd-3',
    } as SseEvent);
    expect(s.pendingApproval?.callId).toBe('call-3');
    // 旧决定（call-9）的消账：不同 callId → 保留现值
    s = chatReducer(s, { type: 'approval_done', callId: 'call-9' });
    expect(s.pendingApproval?.callId).toBe('call-3');
    // 本决定（call-3）的消账：命中 → 清
    s = chatReducer(s, { type: 'approval_done', callId: 'call-3' });
    expect(s.pendingApproval).toBeNull();
  });

  it('shell 实时生命周期：started→挂起 finished held→approval 转换交互卡→决策乐观落定→终局覆写', () => {
    let s = applySseEvent(empty, {
      type: 'tool_call_started',
      callId: 'call-x1',
      tool: 'shell',
    } as SseEvent);
    // 挂起响应 finished：held 中性态（非 ok 非 failed——审批等待期不呈假活动）
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-x1',
      tool: 'shell',
      isError: false,
      summary: '{"error":"Tool \'shell\' awaiting approval: ","status":"confirmation_pending"}',
    } as SseEvent);
    expect(s.items[0]?.kind).toBe('tool');
    if (s.items[0]?.kind === 'tool') expect(s.items[0].status).toBe('held');
    // approval_requested：tool 卡原位转换为交互生命周期卡（无第二张卡）
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-x1',
      tool: 'shell',
      preview: '{"command":"rm -rf /tmp/x"}',
    } as SseEvent);
    expect(s.items).toHaveLength(1);
    expect(s.items[0]?.kind).toBe('interaction');
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('held');
      expect(s.items[0].command).toBe('rm -rf /tmp/x');
    }
    // 决策乐观落定（interaction_settled）→ 已允许摘要即时回显
    s = chatReducer(s, { type: 'interaction_settled', callId: 'call-x1', decision: 'allowed' });
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('settled');
      expect(s.items[0].decision).toBe('allowed');
    }
    // resume 终局 finished（真实结果覆写摘要；乐观决定保留）
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-x1',
      tool: 'shell',
      isError: false,
      summary: '{"output":"done"}',
    } as SseEvent);
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('settled');
      expect(s.items[0].decision).toBe('allowed');
      expect(s.items[0].resultSummary).toContain('done');
    }
  });

  it('ask_user 实时生命周期（无先行 tool 卡）：审批事件直落交互卡，回答乐观落定回显答案', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-ask-1',
      tool: 'ask_user',
      preview: '{"question":"周三几点开会？"}',
    } as SseEvent);
    expect(s.items).toHaveLength(1);
    const card = s.items.find((it) => it.kind === 'interaction');
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('held');
      expect(card.type).toBe('ask');
      expect(card.question).toBe('周三几点开会？');
    }
    // 回答提交成功 → interaction_settled（答案回显卡面，问题保留）
    s = chatReducer(s, {
      type: 'interaction_settled',
      callId: 'call-ask-1',
      decision: 'answered',
      answer: '下午三点',
    });
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('settled');
      expect(s.items[0].decision).toBe('answered');
      expect(s.items[0].answer).toBe('下午三点');
    }
    // resume 终局 finished（截断 JSON 解析失败 → 乐观决定与答案保留）
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-ask-1',
      tool: 'ask_user',
      isError: false,
      summary: '{"answer":"下午三点","question":"周三几点开会',
    } as SseEvent);
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('settled');
      expect(s.items[0].answer).toBe('下午三点');
    }
  });

  it('拒绝回答 declinedEcho：denied 乐观落定不被 ok+固定文案终局翻转（后端 approve 通道回执）', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-9',
      functionCallId: 'call-ask-2',
      tool: 'ask_user',
      preview: '{"question":"继续吗？"}',
    } as SseEvent);
    // 拒绝方向落定（ChatPage declined 标记 → denied + 固定文案不回显）
    s = chatReducer(s, { type: 'interaction_settled', callId: 'call-ask-2', decision: 'denied' });
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].phase).toBe('settled');
      expect(s.items[0].decision).toBe('denied');
      expect(s.items[0].answer).toBe('');
    }
    // 终局 finished：后端按 approve 通道回执 ok + 同款固定文案——保持 denied 灰显
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-ask-2',
      tool: 'ask_user',
      isError: false,
      summary: '{"status":"ok","answer":"（用户选择不回答此问题）","question":"继续吗？"}',
    } as SseEvent);
    if (s.items[0]?.kind === 'interaction') {
      expect(s.items[0].decision).toBe('denied');
      expect(s.items[0].answer).toBe('');
    }
  });

  it('resume 未决重派再停靠：started 不回退交互卡，挂起 finished 保持等待态', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-h',
      tool: 'shell',
      preview: '{"command":"cd"}',
    } as SseEvent);
    // RESUME HELD CALLS 重派（未决定的其他挂起调用再停靠）
    s = applySseEvent(s, {
      type: 'tool_call_started',
      callId: 'call-h',
      tool: 'shell',
    } as SseEvent);
    expect(s.items).toHaveLength(1);
    expect(s.items[0]?.kind).toBe('interaction');
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'call-h',
      tool: 'shell',
      isError: false,
      summary: '{"error":"Tool \'shell\' awaiting approval: ","status":"confirmation_pending"}',
    } as SseEvent);
    if (s.items[0]?.kind === 'interaction') expect(s.items[0].phase).toBe('held');
  });

  it('工具卡 started→finished 状态迁移与 run_error 项', () => {
    let s = applySseEvent(empty, {
      type: 'tool_call_started',
      callId: 'c-1',
      tool: 'code_write',
    } as SseEvent);
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'c-1',
      tool: 'code_write',
      isError: false,
      summary: '写入 3 个文件',
    } as SseEvent);
    const tool = s.items[0];
    if (tool?.kind === 'tool') {
      expect(tool.status).toBe('ok');
      expect(tool.summary).toBe('写入 3 个文件');
    }
    // 现状对齐：ErrorEnvelope 必填 detail（JsonValue | null），brief 样例缺该字段
    s = applySseEvent(s, {
      type: 'run_error',
      runId: 'r-1',
      envelope: { code: 6002, message: '上游服务错误', detail: null, traceId: '' },
    } as SseEvent);
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('run_error');
    expect(s.running).toBe(false);
  });
});

describe('applySseEvent board 通知信号（登记项 3）', () => {
  it('board_message_arrived 记录 boardNotice 摘要（含 reducer 侧到达时刻）', () => {
    const s = applySseEvent(empty, {
      type: 'board_message_arrived',
      fromSession: 'aaaaaaaa-1234-5678',
      channel: 'plan',
      preview: '规划会话：已产出依赖整理草案',
    });
    expect(s.boardNotice).not.toBeNull();
    expect(s.boardNotice?.fromSession).toBe('aaaaaaaa-1234-5678');
    expect(s.boardNotice?.channel).toBe('plan');
    expect(s.boardNotice?.preview).toBe('规划会话：已产出依赖整理草案');
    // arrivedAt 由 reducer 生成（wire 变体无时间字段），断言 ISO 8601 形态
    expect(s.boardNotice?.arrivedAt).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}/);
  });

  it('新板通知整体替换旧通知（提示条只保留最近一条）', () => {
    let s = applySseEvent(empty, {
      type: 'board_message_arrived',
      fromSession: 'aaaaaaaa-old',
      channel: 'plan',
      preview: '第一条',
    });
    s = applySseEvent(s, {
      type: 'board_message_arrived',
      fromSession: 'bbbbbbbb-new',
      channel: 'review',
      preview: '第二条',
    });
    expect(s.boardNotice?.fromSession).toBe('bbbbbbbb-new');
    expect(s.boardNotice?.channel).toBe('review');
    expect(s.boardNotice?.preview).toBe('第二条');
  });

  it('board_notice_dismiss 清空通知（用户点 × 消账）', () => {
    let s = applySseEvent(empty, {
      type: 'board_message_arrived',
      fromSession: 'aaaaaaaa-1234',
      channel: 'plan',
      preview: 'p',
    });
    expect(s.boardNotice).not.toBeNull();
    s = chatReducer(s, { type: 'board_notice_dismiss' });
    expect(s.boardNotice).toBeNull();
  });
});

describe('applySseEvent 缺口事件', () => {
  it('context_compacted 产生居中分隔条项（与回放 compacted 行同形态），不改运行状态', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    const before = s;
    s = applySseEvent(s, { type: 'context_compacted', usedBefore: 100n, usedAfter: 60n });
    expect(s.running).toBe(before.running);
    expect(s.activeRunId).toBe(before.activeRunId);
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('divider');
    if (last?.kind === 'divider') expect(last.variant).toBe('compacted');
  });

  it('steer_accepted 记录 steerNote（组件侧 3 秒消账），steer_note_dismiss 清空', () => {
    let s = applySseEvent(empty, { type: 'steer_accepted', note: 'steer s1 已注入' });
    expect(s.steerNote?.text).toBe('steer s1 已注入');
    expect(s.steerNote?.id).toBeTruthy();
    s = chatReducer(s, { type: 'steer_note_dismiss' });
    expect(s.steerNote).toBeNull();
  });

  it('artifact_created 落产物卡、不改运行状态（审计 P2：原 return state 未消费已落地）', () => {
    const s = applySseEvent(empty, {
      type: 'artifact_created',
      objectKey: 'k',
      digest: 'd',
      filename: 'k',
      mime: 'text/plain',
      size: 1n,
      fileId: 'f',
      origin: 3,
    } as SseEvent);
    expect(s.items).toHaveLength(1);
    expect(s.items[0]?.kind).toBe('artifact');
    expect(s.running).toBe(false);
  });

  it('steer_accepted 不产生消息项（只记 steerNote）、不改运行状态', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    const before = s;
    s = applySseEvent(s, { type: 'steer_accepted', note: 'steer s1 已注入' });
    expect(s.items).toBe(before.items);
    expect(s.running).toBe(before.running);
    expect(s.activeRunId).toBe(before.activeRunId);
    expect(s.steerNote).not.toBeNull();
  });

  it('run_interrupted 收敛 running/streaming 并清除审批挂起', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'text_delta', delta: '半截' });
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-i',
      tool: 'shell',
      preview: 'x',
      suggestions: [],
    });
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: 'user_cancel' });
    expect(s.running).toBe(false);
    expect(s.pendingApproval).toBeNull();
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.streaming).toBe(false);
  });

  it('run_interrupted 挂起收尾（等待审批确认）保留审批卡（C2：卡存活到回填后的 resume）', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-hold',
      tool: 'shell',
      preview: 'rm -rf /tmp/x',
      suggestions: [],
    });
    // 挂起终态复用 run_interrupted，reason 携带 wire RUN_HELD_REASON 稳定标记
    s = applySseEvent(s, {
      type: 'run_interrupted',
      runId: 'r-1',
      reason: '等待审批确认',
    });
    expect(s.running).toBe(false);
    expect(s.activeRunId).toBeNull();
    expect(s.pendingApproval).not.toBeNull();
    expect(s.pendingApproval?.callId).toBe('call-hold');
  });

  it('真实中断时 in-flight 工具卡落 aborted 终态（不误标"等待审批"——审计 P2）', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'tool_call_started', callId: 'c-1', tool: 'shell' });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('running');
    // 用户点打断：reason 非 RUN_HELD_REASON → running 卡落 aborted 中性终态
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: '用户取消' });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('aborted');
  });

  it('挂起收尾（等待审批确认）in-flight 工具卡仍落 held（审批等待语义保留）', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'tool_call_started', callId: 'c-1', tool: 'shell' });
    // 审批挂起复用 run_interrupted：reason=RUN_HELD_REASON → held（等待审批措辞正确）
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: '等待审批确认' });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('held');
  });

  it('中断补发回执（response.status=outcome_unknown）落 aborted——不打成功对勾', () => {
    // adk-runner answer_interrupted：run 被取消时 in-flight 调用先收到
    // outcome_unknown_response 补发回执（isError=false），随后才是 run_interrupted
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'tool_call_started', callId: 'c-1', tool: 'shell' });
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'c-1',
      tool: 'shell',
      isError: false,
      summary:
        '{"status":"outcome_unknown","detail":"the run was cancelled while \'shell\' was in flight"}',
      response: { status: 'outcome_unknown', detail: 'the run was cancelled' },
    });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('aborted');
    // 后续 run_interrupted 到达时卡已终态，不再改写
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: '用户取消' });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('aborted');
  });

  it('cancel_local 本地兜底：running 卡立即落 aborted（abort 后补发回执丢失场景）', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'tool_call_started', callId: 'c-1', tool: 'shell' });
    s = applySseEvent(s, { type: 'text_delta', delta: '半截' });
    // abort SSE 即本地兜底：流断后 outcome_unknown/run_interrupted 不再到达
    s = chatReducer(s, { type: 'cancel_local' });
    expect(s.running).toBe(false);
    expect(s.activeRunId).toBeNull();
    expect(s.pendingApproval).toBeNull();
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('aborted');
    // streaming 气泡同帧落定（不再"仍在打字"假活动）
    const msg = s.items.find((it) => it.kind === 'message');
    if (msg?.kind === 'message') expect(msg.streaming).toBe(false);
    // 幂等：此后 run_interrupted 真实到达不重写终态
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: '用户取消' });
    expect(s.items.find((it) => it.kind === 'tool')?.status).toBe('aborted');
  });
});

describe('replayToItems', () => {
  it('终态事件映射为 UI 项（user/assistant/tool_result）', () => {
    // 现状对齐：EventDto.ordinal 为 bigint，且 meta/inputTokens/outputTokens 为必填可空字段
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: '帮我改代码',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        // 落库形态对齐 translate.rs row_json：工具名在 text 列，meta 仅 {callId, response, isError}
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'code_write',
        meta: { callId: 'c-1', response: { ok: true }, isError: false },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 3n,
        kind: 'message',
        role: 2,
        text: '已完成',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    expect(items.length).toBe(3);
    expect(items[0]?.kind).toBe('message');
    expect(items[1]?.kind).toBe('tool');
    if (items[1]?.kind === 'tool') expect(items[1].tool).toBe('code_write');
    expect(items[2]?.kind).toBe('message');
  });

  // 以下两条样例逐行对照 crates/agent/src/translate.rs 落库定稿形态（业务行）
  it('业务行 call+result 配对合并为一张卡（不产生双卡），result 回填终态', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-9', args: { command: 'ls -la' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-9', response: { out: 'a.txt' }, isError: false },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items.length).toBe(1);
    const tool = items[0];
    expect(tool?.kind).toBe('tool');
    if (tool?.kind === 'tool') {
      expect(tool.tool).toBe('shell');
      expect(tool.callId).toBe('c-9');
      expect(tool.status).toBe('ok');
    }
  });

  it('业务行孤儿 tool_call（无配对 result）落定 unknown 终态——回放禁 running 转圈', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-9', args: { cmd: 'ls' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    const tool = items[0];
    expect(tool?.kind).toBe('tool');
    if (tool?.kind === 'tool') {
      expect(tool.tool).toBe('shell');
      expect(tool.callId).toBe('c-9');
      expect(tool.status).toBe('unknown');
    }
  });

  it('isError 决定 failed 且 summary 派生错误摘要（回放 summary 不再恒空）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_result',
        role: 4,
        text: 'code_write',
        meta: { callId: 'c-10', response: { error: '磁盘已满' }, isError: true },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    const failed = items[0];
    if (failed?.kind === 'tool') {
      expect(failed.status).toBe('failed');
      expect(failed.summary).toBe('磁盘已满');
    }
  });

  it('中断补发回执（response.status=outcome_unknown）回放落 aborted 中性终态', () => {
    // 被打断 run 的 in-flight 回执落库行（adk-runner answer_interrupted）：
    // isError=false——原实现回放呈 ✓ 成功对勾 + cancelled 文本（成功暗示误导）；
    // 结构化判定落 aborted（实时 tool_call_finished 同口径）
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: {
          callId: 'c-cancel',
          response: {
            status: 'outcome_unknown',
            detail: "the run was cancelled while 'shell' was in flight",
          },
          isError: false,
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    const t = items[0];
    expect(t?.kind).toBe('tool');
    if (t?.kind === 'tool') expect(t.status).toBe('aborted');
  });

  it('确认挂起响应（status=confirmation_pending）转换为交互生命周期卡 held 相位而非 failed（业务行旧 isError=true 形态）', () => {
    // 用户实测死锁链一环：ask_user 挂起时工具以 pending 响应收尾——C2 修复前
    // 落库行 isError=true，回放渲染红色失败卡；等待语义按 adk-core 同口径豁免，
    // 且聚合为单一生命周期卡（held 相位，等待表标注后升级 pending 交互态）
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'c-hold',
          response: {
            error: "Tool 'ask_user' is waiting for the user's reply",
            status: 'confirmation_pending',
          },
          isError: true,
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    const held = items[0];
    expect(held?.kind).toBe('interaction');
    if (held?.kind === 'interaction') {
      expect(held.phase).toBe('held');
      expect(held.type).toBe('ask');
      expect(held.decision).toBeNull();
    }
  });

  it('确认挂起响应 codec 行（error 键误判无 isError 字段）同样聚合为 held 生命周期卡', () => {
    // codec 行 result 无 isError 字段、由 response error 键判 failed——挂起响应
    // 带 error 键（等待原因），不豁免即误判红卡
    const codecResultMeta = {
      id: 's:2',
      timestamp: '2026-01-01T00:00:01Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts: [
        {
          functionResponse: {
            name: 'ask_user',
            response: {
              error: "Tool 'ask_user' is waiting for the user's reply",
              status: 'confirmation_pending',
            },
          },
          id: 'fc-hold',
        },
      ],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_result',
        role: 2,
        text: null,
        meta: codecResultMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    const held = items[0];
    expect(held?.kind).toBe('interaction');
    if (held?.kind === 'interaction') {
      expect(held.phase).toBe('held');
    }
  });

  // codec 行（Runner 落库，meta=RowMeta）：text 列是模型伴随正文，工具名在 parts
  it('codec 行解析：思考 part / 伴随正文 / FunctionCall part 按模型输出顺序落行（思考行 → assistant 正文 → 工具卡）', () => {
    const rowMeta = {
      id: 's:1',
      timestamp: '2026-01-01T00:00:00Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts: [
        { thinking: '先看看目录结构' },
        { name: 'read_file', args: { path: 'src/main.rs' }, id: 'fc-1' },
      ],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 2,
        text: '先看看目录结构',
        meta: rowMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        // 配对 result（codec 形态：functionResponse 包裹，无 isError——由 error 键判）
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: null,
        meta: {
          id: 's:2',
          timestamp: '2026-01-01T00:00:01Z',
          invocation_id: 'inv-1',
          branch: '',
          author: 'model',
          actions: {},
          parts: [
            { functionResponse: { name: 'read_file', response: { text: '...' } }, id: 'fc-1' },
          ],
          usage: null,
          finish_reason: null,
          partial: false,
          turn_complete: true,
          llm_request: null,
          long_running_tool_ids: [],
          provider_metadata: {},
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    // 行序对齐参照实现（reasoning → assistantText → toolCall，与实时流同序）：
    // 思考 part 落思考行，text 列伴随正文落 assistant 行（先于工具卡），
    // FunctionCall part 落工具卡（配对 result 回填 ok）
    expect(items.map((it) => it.kind)).toEqual(['reasoning', 'message', 'tool']);
    const reasoning = items[0];
    const msg = items[1];
    if (reasoning?.kind === 'reasoning') expect(reasoning.text).toBe('先看看目录结构');
    if (msg?.kind === 'message') expect(msg.text).toBe('先看看目录结构');
    const tool = items[2];
    if (tool?.kind === 'tool') {
      expect(tool.tool).toBe('read_file');
      expect(tool.callId).toBe('fc-1');
      expect(tool.status).toBe('ok');
      expect(tool.args).toContain('src/main.rs');
    }
  });

  it('codec 行孤儿（异常中断 outcome_unknown）落定 unknown，工具名从 parts 派生', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 2,
        text: null,
        meta: {
          id: 's:1',
          timestamp: '2026-01-01T00:00:00Z',
          invocation_id: 'inv-1',
          branch: '',
          author: 'model',
          actions: {},
          parts: [{ name: 'shell', args: { command: 'cargo build' } }],
          usage: null,
          finish_reason: null,
          partial: false,
          turn_complete: false,
          llm_request: null,
          long_running_tool_ids: [],
          provider_metadata: {},
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items.length).toBe(1);
    const tool = items[0];
    if (tool?.kind === 'tool') {
      // text 列 None → 工具名从 FunctionCall part 取（unknown 泛滥修复）
      expect(tool.tool).toBe('shell');
      expect(tool.status).toBe('unknown');
    }
  });

  it('工具名与参数全空才回落 unknown 标签（从 args 派生命令/路径）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: '',
        meta: { callId: 'c-20', args: { path: 'src/lib.rs' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    const tool = items[0];
    if (tool?.kind === 'tool') {
      expect(tool.tool).toContain('src/lib.rs');
      expect(tool.tool).not.toBe('unknown');
    }
  });

  it('thinking 行落独立思考行并排在其正文之前（codec parts 与业务 text 两种形态；连续思考并成一块）', () => {
    const codecThinkingMeta = {
      id: 's:1',
      timestamp: '2026-01-01T00:00:00Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts: [{ thinking: '分解任务：先查再改' }],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'thinking',
        role: 2,
        text: null,
        meta: codecThinkingMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'thinking',
        role: 2,
        text: '业务行思考正文',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 3n,
        kind: 'message',
        role: 2,
        text: '结论如下',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    // 思考行在前、正文行在后；中间无可见行的两段思考并成一块
    expect(items.map((it) => it.kind)).toEqual(['reasoning', 'message']);
    const reasoning = items[0];
    const msg = items[1];
    if (reasoning?.kind === 'reasoning') {
      expect(reasoning.text).toContain('分解任务：先查再改');
      expect(reasoning.text).toContain('业务行思考正文');
      // 首块无上一落库行 → 时长未知（不硬造数字）
      expect(reasoning.durationMs).toBeUndefined();
    }
    if (msg?.kind === 'message') expect(msg.text).toBe('结论如下');
  });

  it('同一步的 codec / 业务双形态重复落库去重：codec 行已落的思考与伴随正文，业务行同文本跳过（真机 01a2589e 行 3/4/5）', () => {
    const codecRowMeta = {
      id: 's:1',
      timestamp: '2026-01-01T00:00:05Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts: [
        { thinking: '我来启动子代理' },
        { name: 'start_subagent', args: { name: 'a' }, id: 'c-1' },
      ],
      usage: null,
      finish_reason: 'Stop',
      partial: false,
      turn_complete: false,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const at = (s: number) => `2026-01-01T00:00:0${s}Z`;
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'run_started',
        role: 3,
        text: null,
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(0),
      },
      // codec 行：思考 part + 伴随正文（text 列）+ FunctionCall part
      {
        ordinal: 3n,
        kind: 'tool_call',
        role: 2,
        text: '我来启动子代理',
        meta: codecRowMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: at(5),
      },
      // 业务行：同一步的 message / thinking / tool_call 重复落库
      {
        ordinal: 4n,
        kind: 'message',
        role: 2,
        text: '我来启动子代理',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: at(5),
      },
      {
        ordinal: 5n,
        kind: 'thinking',
        role: 2,
        text: '我来启动子代理',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: at(5),
      },
      {
        ordinal: 6n,
        kind: 'tool_call',
        role: 4,
        text: 'start_subagent',
        meta: { callId: 'c-1', args: { name: 'a' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(5),
      },
    ];
    const items = replayToItems(events);
    expect(items.map((it) => it.kind)).toEqual(['turn_head', 'reasoning', 'message', 'tool']);
    const reasoning = items[1];
    if (reasoning?.kind === 'reasoning') {
      expect(reasoning.text).toBe('我来启动子代理');
      // 时长 = 上一步结束（run_started）→ 本行落库：5 秒
      expect(reasoning.durationMs).toBe(5000);
    }
  });

  it('codec 行 parts 交错（思考 → 正文 → 思考 → 正文）：各段各成一行，顺序即模型输出顺序', () => {
    const meta = {
      id: 's:1',
      timestamp: '2026-01-01T00:00:00Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts: [{ thinking: '先想' }, { text: '第一段' }, { thinking: '再想' }, { text: '第二段' }],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const items = replayToItems([
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: '第一段第二段',
        meta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ]);
    expect(items.map((it) => it.kind)).toEqual(['reasoning', 'message', 'reasoning', 'message']);
    expect(items[0]?.kind === 'reasoning' ? items[0].text : '').toBe('先想');
    expect(items[1]?.kind === 'message' ? items[1].text : '').toBe('第一段');
    expect(items[2]?.kind === 'reasoning' ? items[2].text : '').toBe('再想');
    expect(items[3]?.kind === 'message' ? items[3].text : '').toBe('第二段');
  });

  it('空 assistant 消息（text/thinking 全空）跳过不渲染（空气泡修复）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: '',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'message',
        role: 2,
        text: '有内容的消息',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items.length).toBe(1);
    if (items[0]?.kind === 'message') expect(items[0].text).toBe('有内容的消息');
  });

  it('compacted / model_switched 行渲染分隔条（回放补全）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'compacted',
        role: 3,
        text: 'compaction',
        meta: {},
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'model_switched',
        role: 3,
        text: 'gpt-x -> claude-y',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items.length).toBe(2);
    if (items[0]?.kind === 'divider') expect(items[0].variant).toBe('compacted');
    if (items[1]?.kind === 'divider') {
      expect(items[1].variant).toBe('model_switched');
      expect(items[1].from).toBe('gpt-x');
      expect(items[1].to).toBe('claude-y');
    }
  });

  it('approval_requested 孤儿行（无 tool 行证据）落 unknown 相位生命周期卡（灰色已处理语义）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'approval_requested',
        role: 3,
        text: 'shell',
        meta: { functionCallId: 'fc-9', args: { command: 'rm -rf /tmp/x' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    const row = items[0];
    expect(row?.kind).toBe('interaction');
    if (row?.kind === 'interaction') {
      expect(row.tool).toBe('shell');
      expect(row.phase).toBe('unknown');
      expect(row.command).toBe('rm -rf /tmp/x');
      // 恢复链去重锚：落库行 meta.functionCallId 提取（与等待表/SSE 同键）
      expect(row.callId).toBe('fc-9');
    }
  });

  it('run 起止行收敛为轮次头（Z3：一轮一头 + 时长标注）；usage 行不渲染', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'run_started',
        role: 3,
        text: null,
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'usage',
        role: 3,
        text: null,
        meta: {},
        inputTokens: 10n,
        outputTokens: 5n,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 3n,
        kind: 'run_finished',
        role: 3,
        text: null,
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const head = items[0];
    expect(head?.kind).toBe('turn_head');
    if (head?.kind === 'turn_head') {
      expect(head.state).toBe('done');
      expect(head.durationMs).toBe(2000);
    }
  });

  it('run_error 行：错误 message 取 text 列（meta 仅 {runId}）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'run_error',
        role: 3,
        text: '上游服务超时',
        meta: { runId: 'r-1' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'run_error',
        role: 3,
        text: null,
        meta: { runId: 'r-2' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    const e1 = items[0];
    const e2 = items[1];
    if (e1?.kind === 'run_error') expect(e1.envelope.message).toBe('上游服务超时');
    if (e2?.kind === 'run_error') expect(e2.envelope.message).toBe('未知错误');
  });

  // ── 真机证据回放语义（会话 01a24dcf 行号对照，data/target-summary.txt）──

  it('codec 叙述行与紧随 message 行去重（真机行 3/4、10/11 同文本）', () => {
    const events: EventDto[] = [
      {
        ordinal: 3n,
        kind: 'tool_call',
        role: 2,
        text: '我先快速看一下工作区里有没有相关背景资料，再确定调研方向。',
        meta: { actions: {}, parts: [{ name: 'glob_files', args: { pattern: '**/*' }, id: 'c1' }] },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 4n,
        kind: 'message',
        role: 2,
        text: '我先快速看一下工作区里有没有相关背景资料，再确定调研方向。',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    // 叙述去重后：一条 assistant 气泡（message 行）+ 一张 glob_files 工具卡
    expect(items).toHaveLength(2);
    if (items[0]?.kind === 'message') expect(items[0].text).toContain('我先快速看一下');
    if (items[1]?.kind === 'tool') expect(items[1].tool).toBe('glob_files');
  });

  it('codec 叙述无紧随重复时独立成气泡（不丢内容）', () => {
    const events: EventDto[] = [
      {
        ordinal: 3n,
        kind: 'tool_call',
        role: 2,
        text: '独立叙述文本',
        meta: { actions: {}, parts: [{ name: 'shell', args: { command: 'ls' } }] },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(2);
    if (items[0]?.kind === 'message') expect(items[0].text).toBe('独立叙述文本');
  });

  it('真实输出提取：业务 result response 格式化为 summary（{"matches":[]} 可见）', () => {
    const events: EventDto[] = [
      {
        ordinal: 6n,
        kind: 'tool_call',
        role: 4,
        text: 'glob_files',
        meta: { callId: 'call_e79', args: { pattern: '**/*' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 9n,
        kind: 'tool_result',
        role: 4,
        text: 'glob_files',
        meta: { callId: 'call_e79', isError: false, response: { matches: [] } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    if (items[0]?.kind === 'tool') {
      expect(items[0].status).toBe('ok');
      // 真实输出可见（JSON pretty）——不再恒空
      expect(items[0].summary).toContain('matches');
    }
  });

  it('双形态 call 行去重：codec 行与业务行同 callId 并存只落一张卡（真机 01a250b8 证据）', () => {
    // codec tool_call 行（parts 含 FunctionCall）与业务 tool_call 行同 callId 先后落库
    // ——原实现双卡（先到 unknown 滞留 + 后到回填），修复后先到卡吸收后到行
    const codecCallMeta = {
      timestamp: '2026-01-01T00:00:00Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'root',
      actions: {},
      parts: [
        { thinking: '用户想让我提问' },
        { name: 'ask_user', args: { question: '你更偏好哪种研究输出形式？' }, id: 'call_a574' },
      ],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 3n,
        kind: 'tool_call',
        role: 2,
        text: null,
        meta: codecCallMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 5n,
        kind: 'tool_call',
        role: 4,
        text: 'ask_user',
        meta: { callId: 'call_a574', args: { question: '你更偏好哪种研究输出形式？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 8n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'call_a574',
          isError: false,
          response: {
            error: "Tool 'ask_user' is waiting for the user's reply",
            status: 'confirmation_pending',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
      {
        ordinal: 10n,
        kind: 'approval_requested',
        role: 4,
        text: 'ask_user',
        meta: { functionCallId: 'call_a574', args: { question: '你更偏好哪种研究输出形式？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:03Z',
      },
      {
        ordinal: 16n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'call_a574',
          isError: false,
          response: {
            status: 'ok',
            answer: '深度调研报告',
            question: '你更偏好哪种研究输出形式？',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:04Z',
      },
    ];
    const items = replayToItems(events);
    const cards = items.filter((it) => it.kind === 'interaction');
    // 全生命周期证据聚合为唯一一张卡（无重复/无 unknown 滞留卡）
    expect(cards).toHaveLength(1);
    const only = cards[0];
    if (only?.kind === 'interaction') {
      expect(only.phase).toBe('settled');
      expect(only.decision).toBe('answered');
      expect(only.answer).toBe('深度调研报告');
    }
  });

  it('双形态 result 行去重：codec 回填后同 callId 业务 result 不再落第二张卡', () => {
    // 真机行 8（codec tool_result，parts.functionResponse）与行 9（业务行同 callId）并存
    const codecResultMeta = {
      timestamp: '2026-01-01T00:00:01Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'root',
      actions: {},
      parts: [
        { functionResponse: { name: 'glob_files', response: { matches: [] } }, id: 'call_e79' },
      ],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 6n,
        kind: 'tool_call',
        role: 4,
        text: 'glob_files',
        meta: { callId: 'call_e79', args: { pattern: '**/*' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 8n,
        kind: 'tool_result',
        role: 2,
        text: '',
        meta: codecResultMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 9n,
        kind: 'tool_result',
        role: 4,
        text: 'glob_files',
        meta: { callId: 'call_e79', isError: false, response: { matches: [] } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    // call 卡 1 张（回填一次），业务 result 重复行被 settledCalls 去重
    expect(items).toHaveLength(1);
    if (items[0]?.kind === 'tool') expect(items[0].status).toBe('ok');
  });

  it('占位句历史行过滤：message / approval_requested 的 "Tool confirmation required" 行跳过', () => {
    const events: EventDto[] = [
      {
        ordinal: 17n,
        kind: 'approval_requested',
        role: 2,
        text: "Tool confirmation required for 'ask_user'. Provide approve/deny.",
        meta: { actions: { tool_confirmation: {} } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 18n,
        kind: 'message',
        role: 2,
        text: "Tool confirmation required for 'ask_user'. Provide approve/deny.",
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        // 业务审批行（role4）保留
        ordinal: 19n,
        kind: 'approval_requested',
        role: 4,
        text: 'ask_user',
        meta: { args: { question: '' }, functionCallId: 'call_1255' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    expect(items[0]?.kind).toBe('interaction');
  });

  it('空 user 行过滤（resume 落库空行——真机 ordinal 30）', () => {
    const events: EventDto[] = [
      {
        ordinal: 30n,
        kind: 'message',
        role: 1,
        text: '',
        meta: { actions: {} },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 31n,
        kind: 'message',
        role: 1,
        text: '正常用户输入',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    if (items[0]?.kind === 'message') expect(items[0].text).toBe('正常用户输入');
  });

  it('期B B2 回放轻引用：用户行 codec meta 注锚 InlineData → 附件元数据随行（fileId 锚）', () => {
    const events: EventDto[] = [
      {
        ordinal: 40n,
        kind: 'message',
        role: 1,
        text: '看这张图',
        meta: {
          id: 's:40',
          timestamp: '2026-01-01T00:00:00Z',
          invocation_id: 'inv-40',
          branch: '',
          author: 'user',
          actions: {},
          parts: [
            {
              mime_type: 'image/png',
              data: [137, 80, 78, 71],
              uri: 'adk-attachment://01800000-0000-7000-8000-000000000001',
              annotations: {
                fileId: '01800000-0000-7000-8000-000000000001',
                mime: 'image/png',
                size: 4,
              },
            },
          ],
          usage: null,
          finish_reason: null,
          partial: false,
          turn_complete: true,
          llm_request: null,
          long_running_tool_ids: [],
          provider_metadata: {},
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.attachments).toHaveLength(1);
    expect(it.attachments?.[0]?.fileId).toBe('01800000-0000-7000-8000-000000000001');
    expect(it.attachments?.[0]?.kind).toBe(1);
    expect(it.attachments?.[0]?.url).toBeUndefined();
  });

  it('期B B2 纯图 user 行（空文本+注锚附件）：出附件行不静默丢弃', () => {
    const events: EventDto[] = [
      {
        ordinal: 41n,
        kind: 'message',
        role: 1,
        text: '',
        meta: {
          id: 's:41',
          timestamp: '2026-01-01T00:00:00Z',
          invocation_id: 'inv-41',
          branch: '',
          author: 'user',
          actions: {},
          parts: [
            {
              mime_type: 'image/jpeg',
              data: [1, 2],
              uri: 'adk-attachment://01800000-0000-7000-8000-000000000002',
              annotations: {
                fileId: '01800000-0000-7000-8000-000000000002',
                mime: 'image/jpeg',
                size: 2,
              },
            },
          ],
          usage: null,
          finish_reason: null,
          partial: false,
          turn_complete: true,
          llm_request: null,
          long_running_tool_ids: [],
          provider_metadata: {},
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.attachments).toHaveLength(1);
  });

  // item 272 G2：注锚泛化（image 与非图同收，kind 自 mime 推）——非图附件回放
  // 下载胶囊的数据源。存量行无锚依旧为空（登记限制仅新行生效）。
  const g2UserRow = (ordinal: bigint, text: string, parts: JsonValue[]): EventDto[] => [
    {
      ordinal,
      kind: 'message',
      role: 1,
      text,
      meta: {
        id: `s:${ordinal}`,
        timestamp: '2026-01-01T00:00:00Z',
        invocation_id: `inv-${ordinal}`,
        branch: '',
        author: 'user',
        actions: {},
        parts,
        usage: null,
        finish_reason: null,
        partial: false,
        turn_complete: true,
        llm_request: null,
        long_running_tool_ids: [],
        provider_metadata: {},
      },
      inputTokens: null,
      outputTokens: null,
      createdAt: '2026-01-01T00:00:00Z',
    },
  ];

  it('item 272 G2 非图注锚 InlineData：附件随行（kind=3、name 文件 1）', () => {
    const items = replayToItems(
      g2UserRow(42n, '给到资料', [
        {
          mime_type: 'application/pdf',
          data: [1, 2, 3],
          uri: 'adk-attachment://01800000-0000-7000-8000-00000000000a',
          annotations: {
            fileId: '01800000-0000-7000-8000-00000000000a',
            mime: 'application/pdf',
            size: 3,
          },
        },
      ]),
    );
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.text).toBe('给到资料');
    expect(it.attachments).toHaveLength(1);
    expect(it.attachments?.[0]?.fileId).toBe('01800000-0000-7000-8000-00000000000a');
    expect(it.attachments?.[0]?.kind).toBe(3);
    expect(it.attachments?.[0]?.name).toBe('文件 1');
    expect(it.attachments?.[0]?.mime).toBe('application/pdf');
    expect(it.attachments?.[0]?.url).toBeUndefined();
  });

  it('item 272 G2 混合注锚：图片/文件按类分计数（图片 1、文件 1）', () => {
    const items = replayToItems(
      g2UserRow(43n, '', [
        {
          mime_type: 'image/png',
          data: [137, 80],
          annotations: { fileId: 'f-img', mime: 'image/png', size: 2 },
        },
        {
          mime_type: 'application/zip',
          data: [9, 9, 9],
          annotations: { fileId: 'f-zip', mime: 'application/zip', size: 3 },
        },
      ]),
    );
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.attachments).toHaveLength(2);
    expect(it.attachments?.[0]).toMatchObject({ fileId: 'f-img', kind: 1, name: '图片 1' });
    expect(it.attachments?.[1]).toMatchObject({ fileId: 'f-zip', kind: 3, name: '文件 1' });
  });

  // item 272 G3 渲染面防御：`[附件 file …]` 标记行（executor.rs attachment_note_line
  // 单源——模型可见 fileId 暴露面，codec 落库拼进 text 列）不进回放气泡。
  // Backend 同批锚层剥离主改；此处兜旧会话回放/联调窗口。
  it('item 272 G3 标记行剥离：混合形态正文保留、标记行不渲染', () => {
    const items = replayToItems(
      g2UserRow(44n, '看这张图\n[附件 file 01800000-0000-7000-8000-000000000001: image/png]', [
        {
          mime_type: 'image/png',
          data: [1],
          annotations: { fileId: 'f-img', mime: 'image/png', size: 1 },
        },
      ]),
    );
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.text).toBe('看这张图');
    expect(it.attachments).toHaveLength(1);
  });

  it('item 272 G3 纯标记行（二进制直通+锚）：剥空后仍出附件行不静默丢弃', () => {
    const items = replayToItems(
      g2UserRow(45n, '[附件 file 01800000-0000-7000-8000-00000000000b: application/pdf]', [
        {
          mime_type: 'application/pdf',
          data: [1, 2],
          annotations: { fileId: 'f-pdf', mime: 'application/pdf', size: 2 },
        },
      ]),
    );
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    // 剥空文本与实时态同形（纯附件发送无气泡）——附件行照出
    expect(it.text).toBe('');
    expect(it.attachments).toHaveLength(1);
    expect(it.attachments?.[0]?.fileId).toBe('f-pdf');
  });

  // item 316 G7 F-5（G2 前端收口回归锁）：后端注锚泛化后非图 InlineData 无 uri、
  // 纯文件消息（无正文）回放不再整行丢弃；多非图按「文件 N」分计数。
  it('F-5 G2 纯文件消息（无正文、非图锚、无 uri）：回放保留并产出 文件 1/文件 2', () => {
    const items = replayToItems(
      g2UserRow(46n, '', [
        {
          mime_type: 'application/pdf',
          data: [1, 2],
          annotations: { fileId: 'f-pdf-1', mime: 'application/pdf', size: 2 },
        },
        {
          mime_type: 'application/zip',
          data: [3, 4, 5],
          annotations: { fileId: 'f-zip-1', mime: 'application/zip', size: 3 },
        },
      ]),
    );
    expect(items).toHaveLength(1);
    const it = items[0];
    if (it?.kind !== 'message' || it.role !== 'user') throw new Error('应为用户消息行');
    expect(it.text).toBe('');
    expect(it.attachments?.map((a) => ({ fileId: a.fileId, name: a.name, kind: a.kind }))).toEqual([
      { fileId: 'f-pdf-1', name: '文件 1', kind: 3 },
      { fileId: 'f-zip-1', name: '文件 2', kind: 3 },
    ]);
  });

  it('审批行双键提取：questions JSON 串数组取首项 question（unknown 相位卡 question 字段）', () => {
    const events: EventDto[] = [
      {
        ordinal: 13n,
        kind: 'approval_requested',
        role: 4,
        text: 'ask_user',
        meta: {
          functionCallId: 'call_1255',
          args: {
            questions:
              '[{"question": "这次调研的重点方向是什么?", "header": "调研方向", "options": []}]',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    const items = replayToItems(events);
    if (items[0]?.kind === 'interaction') {
      expect(items[0].question).toBe('这次调研的重点方向是什么?');
    }
  });

  // ── 交互生命周期聚合（三件套散落终结：真机会话 01a24f54 证据形态）──

  it('ask_user 全生命周期聚合：call 行+挂起 result+审批行+回答 result → 单一 settled 卡（含问题与回答）', () => {
    // 真机形态：业务 tool_call（行 24）→ 挂起 result（行 27）→ 审批行（行 29）→
    // 二轮挂起（行 35/37 重放）→ 终局回答 result（行 42 response.answer）
    const events: EventDto[] = [
      {
        ordinal: 24n,
        kind: 'tool_call',
        role: 4,
        text: 'ask_user',
        meta: { callId: 'call_53f7', args: { question: '你关注 AI 的哪个方向？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 27n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'call_53f7',
          isError: false,
          response: {
            error: "Tool 'ask_user' is waiting for the user's reply",
            status: 'confirmation_pending',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 29n,
        kind: 'approval_requested',
        role: 4,
        text: 'ask_user',
        meta: { functionCallId: 'call_53f7', args: { question: '你关注 AI 的哪个方向？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
      {
        ordinal: 35n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'call_53f7',
          isError: false,
          response: {
            error: "Tool 'ask_user' is waiting for the user's reply",
            status: 'confirmation_pending',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:03Z',
      },
      {
        ordinal: 42n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'call_53f7',
          isError: false,
          response: { status: 'ok', answer: 'agent 技术', question: '你关注 AI 的哪个方向？' },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:04Z',
      },
    ];
    const items = replayToItems(events);
    // 三处证据聚合为一张卡（无独立审批行/无 held 第二卡），重复挂起 result 不落卡
    expect(items).toHaveLength(1);
    const card = items[0];
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('settled');
      expect(card.type).toBe('ask');
      expect(card.decision).toBe('answered');
      expect(card.question).toBe('你关注 AI 的哪个方向？');
      expect(card.answer).toBe('agent 技术');
    }
  });

  it('ask_user 回答占位机器文本（The user has confirmed）视同无文本——answer 空串', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'ask_user',
        meta: { callId: 'c-a1', args: { question: '继续吗？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'c-a1',
          isError: false,
          response: { status: 'ok', answer: 'The user has confirmed', question: '继续吗？' },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    if (items[0]?.kind === 'interaction') {
      expect(items[0].phase).toBe('settled');
      expect(items[0].decision).toBe('answered');
      expect(items[0].answer).toBe('');
    }
  });

  it('前端拒绝固定文案回执的回放：ok+固定文案落 denied 灰显（刷新不漂移为已回答+文案回显）', () => {
    // 前端拒绝按钮 → 固定文案走 /api/ask-answer → 后端 approve 通道原样回执落库
    // （无 deny 语义标记）——回放侧凭文案识别，与实时乐观落定同灰显口径
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'ask_user',
        meta: { callId: 'c-deny', args: { question: '继续吗？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'ask_user',
        meta: {
          callId: 'c-deny',
          isError: false,
          response: { status: 'ok', answer: '（用户选择不回答此问题）', question: '继续吗？' },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    if (items[0]?.kind === 'interaction') {
      expect(items[0].phase).toBe('settled');
      expect(items[0].decision).toBe('denied');
      // 固定文案不回显为回答（灰显「已拒绝回答」——拒绝语义不被伪装成普通回答）
      expect(items[0].answer).toBe('');
    }
  });

  it('shell 审批后允许执行（真失败）：call+挂起+审批+终局 error → settled 已允许 + 失败详情红显', () => {
    // 真机形态：空参 shell（行 7）→ 挂起（行 12）→ 审批（行 14）→ resume 后
    // invalid_input 真失败（行 20）——已允许但执行失败，生命周期卡如实呈现
    const events: EventDto[] = [
      {
        ordinal: 7n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'call_8e43', args: {} },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 12n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: {
          callId: 'call_8e43',
          isError: false,
          response: { error: "Tool 'shell' awaiting approval: ", status: 'confirmation_pending' },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 14n,
        kind: 'approval_requested',
        role: 4,
        text: 'shell',
        meta: { functionCallId: 'call_8e43', args: {} },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
      {
        ordinal: 20n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: {
          callId: 'call_8e43',
          isError: true,
          response: {
            error:
              'tool.invalid_input: invalid arguments for \'shell\': arguments: "command" is a required property.',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:03Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const card = items[0];
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('settled');
      expect(card.type).toBe('exec');
      expect(card.decision).toBe('allowed');
      expect(card.resultIsError).toBe(true);
      expect(card.resultSummary).toContain('invalid_input');
    }
  });

  it('shell 拒绝决定证据（denied by operator 文案）→ settled 已拒绝', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-deny', args: { command: 'rm -rf /tmp/x' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: {
          callId: 'c-deny',
          isError: true,
          response: {
            error: 'tool.shell.denied: Shell command denied by operator: 危险操作',
          },
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 3n,
        kind: 'approval_requested',
        role: 4,
        text: 'shell',
        meta: { functionCallId: 'c-deny', args: { command: 'rm -rf /tmp/x' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    if (items[0]?.kind === 'interaction') {
      expect(items[0].phase).toBe('settled');
      expect(items[0].decision).toBe('denied');
      expect(items[0].resultSummary).toContain('危险操作');
    }
  });

  it('白名单 shell（无挂起/审批证据）保持普通工具卡（生命周期转换不误伤）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-ok', args: { command: 'ls' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 4,
        text: 'shell',
        meta: { callId: 'c-ok', isError: false, response: { output: 'a.txt' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    expect(items[0]?.kind).toBe('tool');
  });

  it('codec 挂起 result + 业务审批行跨形态聚合（同 callId 双形态证据合并单卡）', () => {
    // 真机形态：挂起 result 走 codec 行（无 isError 字段），审批行走业务行
    const codecResultMeta = {
      timestamp: '2026-01-01T00:00:01Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'root',
      actions: {},
      parts: [
        {
          functionResponse: {
            name: 'ask_user',
            response: {
              error: "Tool 'ask_user' is waiting for the user's reply",
              status: 'confirmation_pending',
            },
          },
          id: 'call_x9',
        },
      ],
      usage: null,
      finish_reason: null,
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'ask_user',
        meta: { callId: 'call_x9', args: { question: '几点开会？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'tool_result',
        role: 2,
        text: '',
        meta: codecResultMeta,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:01Z',
      },
      {
        ordinal: 3n,
        kind: 'approval_requested',
        role: 4,
        text: 'ask_user',
        meta: { functionCallId: 'call_x9', args: { question: '几点开会？' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:02Z',
      },
    ];
    const items = replayToItems(events);
    // call 卡（吸收挂起 result 与审批行）+ 无第二卡
    expect(items).toHaveLength(1);
    if (items[0]?.kind === 'interaction') {
      expect(items[0].phase).toBe('held');
      expect(items[0].question).toBe('几点开会？');
    }
  });
});

describe('chatReducer 装载终态（骨架屏面）', () => {
  it('reset 置位 loaded（骨架屏收敛），replay_failed 置位 loaded+loadFailed', () => {
    const loaded = chatReducer(empty, { type: 'reset', items: [] });
    expect(loaded.loaded).toBe(true);
    expect(loaded.loadFailed).toBe(false);
    const failed = chatReducer(empty, { type: 'replay_failed' });
    expect(failed.loaded).toBe(true);
    expect(failed.loadFailed).toBe(true);
    // 成功终态覆盖失败标记（重试成功后横幅收敛）
    const recovered = chatReducer(failed, { type: 'reset', items: [] });
    expect(recovered.loadFailed).toBe(false);
  });
});

describe('applySseEvent 子代理三变体（协议 v4，subagent P3 Task 6）', () => {
  it('subagent_started_upserts_map：started 按 id upsert 状态卡 map', () => {
    const s = applySseEvent(empty, {
      type: 'subagent_started',
      subagent: snapSubagent({ id: 'sa-9', status: 'queued' }),
    });
    const entry = s.subagents['sa-9'];
    if (!entry) throw new Error('started 后 map 应有 sa-9 条目');
    expect(entry.status).toBe('queued');
    expect(entry.name).toBe('调查员');
    expect(Object.keys(s.subagents).length).toBe(1);
  });

  // mode 字段透传回归（fork Task 5）：reducer 整条替换 upsert 不做值改写——
  // wire 快照携带的 mode 原样入 map（fork 徽标消费前提）
  it('subagent mode 字段透传：fork/fresh 快照原样入 map', () => {
    let s = applySseEvent(empty, {
      type: 'subagent_started',
      subagent: snapSubagent({ id: 'sa-fork', mode: 'fork' }),
    });
    expect(s.subagents['sa-fork']?.mode).toBe('fork');
    s = applySseEvent(s, {
      type: 'subagent_finished',
      subagent: snapSubagent({ id: 'sa-fork', mode: 'fork', status: 'completed' }),
    });
    expect(s.subagents['sa-fork']?.mode).toBe('fork');
    const s2 = applySseEvent(empty, {
      type: 'subagent_started',
      subagent: snapSubagent({ id: 'sa-fresh', mode: 'fresh' }),
    });
    expect(s2.subagents['sa-fresh']?.mode).toBe('fresh');
  });

  it('subagent_finished_updates_entry：finished 叠加终态快照（整条替换同 id 条目）', () => {
    let s = applySseEvent(empty, {
      type: 'subagent_started',
      subagent: snapSubagent({ id: 'sa-1', status: 'running', resultPreview: null }),
    });
    s = applySseEvent(s, {
      type: 'subagent_finished',
      subagent: snapSubagent({
        id: 'sa-1',
        status: 'completed',
        resultPreview: '根因是版本漂移',
        runs: 2,
      }),
    });
    const entry = s.subagents['sa-1'];
    if (!entry) throw new Error('finished 后 map 应仍有 sa-1 条目');
    expect(entry.status).toBe('completed');
    expect(entry.resultPreview).toBe('根因是版本漂移');
    expect(entry.runs).toBe(2);
    // 同 id 单条目：upsert 不追加
    expect(Object.keys(s.subagents).length).toBe(1);
  });

  // running 转换（协议 v6 状态链）：排队卡跳"运行中"的转换事件——started(queued)
  // 后 run 开跑（后端 worker claim 时点）推 running，徽标不再空窗到 finished。
  // 快照整条替换 upsert 同款（无单调依赖——恢复轮 waiting→running 同通道合法）
  it('subagent_running_transitions_entry：running 转换把 queued 条目拉成运行中', () => {
    let s = applySseEvent(empty, {
      type: 'subagent_started',
      subagent: snapSubagent({ id: 'sa-2', status: 'queued', runs: 0 }),
    });
    expect(s.subagents['sa-2']?.status).toBe('queued');
    s = applySseEvent(s, {
      type: 'subagent_running',
      subagent: snapSubagent({ id: 'sa-2', status: 'running', runs: 1, toolCount: 0n }),
    });
    const entry = s.subagents['sa-2'];
    if (!entry) throw new Error('running 后 map 应仍有 sa-2 条目');
    expect(entry.status).toBe('running');
    expect(entry.runs).toBe(1);
    // 同 id 单条目：转换 upsert 不追加
    expect(Object.keys(s.subagents).length).toBe(1);
    // waiting→running 恢复轮同通道（审批 decide 后重跑——状态被拉回运行中）
    s = applySseEvent(s, {
      type: 'subagent_waiting_approval',
      subagent: snapSubagent({ id: 'sa-2', status: 'waitingForHuman' }),
    });
    expect(s.subagents['sa-2']?.status).toBe('waitingForHuman');
    s = applySseEvent(s, {
      type: 'subagent_running',
      subagent: snapSubagent({ id: 'sa-2', status: 'running' }),
    });
    expect(s.subagents['sa-2']?.status).toBe('running');
  });

  it('subagents_loaded_hydrates：GET 回读列表整体 hydrate map（goal_loaded 先例同款）', () => {
    const s = chatReducer(empty, {
      type: 'subagents_loaded',
      subagents: [
        snapSubagent({ id: 'sa-1', status: 'completed' }),
        snapSubagent({ id: 'sa-2', status: 'failed', errorPreview: '超预算' }),
      ],
    });
    expect(Object.keys(s.subagents).length).toBe(2);
    expect(s.subagents['sa-1']?.status).toBe('completed');
    expect(s.subagents['sa-2']?.errorPreview).toBe('超预算');
    // 空列表 hydrate = 清空（会话无子代理语义）
    const cleared = chatReducer(s, { type: 'subagents_loaded', subagents: [] });
    expect(Object.keys(cleared.subagents).length).toBe(0);
  });

  // 形态重构批：POST /subagents/{id}/cancel 落账回包的单条 upsert（空闲会话页
  // 无 SSE 通道时的唯一即时刷新路径——与 SSE 推送同值幂等，共用 upsert 辅助）
  it('subagent_upsert_updates_entry：取消回包快照单条写回（同 id 幂等不追加）', () => {
    let s = chatReducer(empty, {
      type: 'subagents_loaded',
      subagents: [snapSubagent({ id: 'sa-1', status: 'running' })],
    });
    s = chatReducer(s, {
      type: 'subagent_upsert',
      subagent: snapSubagent({ id: 'sa-1', status: 'cancelled', errorPreview: '用户停止' }),
    });
    expect(s.subagents['sa-1']?.status).toBe('cancelled');
    expect(s.subagents['sa-1']?.errorPreview).toBe('用户停止');
    // 同 id 单条目：upsert 不追加；其余条目不受影响
    s = chatReducer(s, {
      type: 'subagent_upsert',
      subagent: snapSubagent({ id: 'sa-9', status: 'queued' }),
    });
    expect(Object.keys(s.subagents).length).toBe(2);
    expect(s.subagents['sa-1']?.status).toBe('cancelled');
  });
});

describe('chatReducer 会话切换过渡（P1 审计 #4）', () => {
  it('session_switching 归零全态：有 items/loaded 的旧会话态切换后回骨架屏', () => {
    // 旧会话满载态：items + loaded（回放装载完成）+ running + usage
    let s = chatReducer(empty, {
      type: 'reset',
      items: [{ kind: 'message', id: 'o-1', role: 'user', text: '旧会话内容' }],
    });
    s = applySseEvent(s, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'context_usage', used: 1000n, window: 200000n, breakdown: [] });
    expect(s.items.length).toBe(2); // 旧会话内容 + run_started 轮次头
    expect(s.loaded).toBe(true);
    expect(s.running).toBe(true);
    // 切换瞬间归零：items 空 + loaded=false（骨架屏）+ 运行态/内存态一并清
    const switched = chatReducer(s, { type: 'session_switching' });
    expect(switched.items).toHaveLength(0);
    expect(switched.loaded).toBe(false);
    expect(switched.loadFailed).toBe(false);
    expect(switched.running).toBe(false);
    expect(switched.usage).toBeNull();
    expect(switched.steerNote).toBeNull();
    expect(switched.pendingApproval).toBeNull();
  });

  it('session_switching 后回包 reset 重建新会话（loaded 收敛骨架屏）', () => {
    let s = chatReducer(empty, {
      type: 'reset',
      items: [{ kind: 'message', id: 'o-1', role: 'user', text: '旧会话内容' }],
    });
    s = chatReducer(s, { type: 'session_switching' });
    // 请求在途：骨架屏期（空 items + loaded=false——MessageList 渲染脉冲骨架）
    expect(s.items).toHaveLength(0);
    expect(s.loaded).toBe(false);
    // 新会话回包：装载终态重建
    s = chatReducer(s, {
      type: 'reset',
      items: [{ kind: 'message', id: 'o-2', role: 'user', text: '新会话内容' }],
    });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]?.kind === 'message' && s.items[0]?.text).toBe('新会话内容');
    expect(s.loaded).toBe(true);
  });
  it('goal_loaded 先于 reset 到达时快照不被冲掉（回放装载时序回归——真机 goal 卡空缺根因）', () => {
    // GET goal 快照回包快于 events 全量回放：goal_loaded 先落、reset 后到——
    // reset 保留 goal 现值（装载 effect 不因 reset 重跑，冲掉即永久空缺）
    const s = chatReducer(empty, { type: 'goal_loaded', goal: null });
    const withGoal = applySseEvent(s, {
      type: 'goal_updated',
      goal: {
        goalId: 'g-1',
        sessionId: 's-1',
        objective: '时序回归目标',
        status: 'active',
        pauseReason: null,
        tokenBudget: null,
        tokensUsed: 0n,
        runSeq: 1n,
        consecutiveEmptyRuns: 0,
        timeUsedSeconds: 0n,
        createdAt: '2026-12-08T00:00:00Z',
        updatedAt: '2026-12-08T00:00:00Z',
      },
    });
    const reset = chatReducer(withGoal, {
      type: 'reset',
      items: [{ kind: 'message', id: 'o-1', role: 'user', text: '内容' }],
    });
    expect(reset.loaded).toBe(true);
    expect(reset.goal?.objective).toBe('时序回归目标');
  });
});

describe('chatReducer artifact_created 产物卡（审计 P2）', () => {
  it('artifact_created 落产物卡项（objectKey/digest 承载）', () => {
    const s = applySseEvent(empty, {
      type: 'artifact_created',
      objectKey: 'uploads/t1/u1/report-final.png',
      digest: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
      filename: 'report-final.png',
      mime: 'image/png',
      size: 2048n,
      fileId: 'file-9',
      origin: 3,
    } as SseEvent);
    const a = s.items[0];
    expect(a?.kind).toBe('artifact');
    if (a?.kind === 'artifact') {
      expect(a.objectKey).toBe('uploads/t1/u1/report-final.png');
      expect(a.digest).toBe('a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90');
      // 后端联动批 4：元信息扩展承载（filename/mime/size/fileId——渲染与下载通道）
      expect(a.filename).toBe('report-final.png');
      expect(a.mime).toBe('image/png');
      expect(a.size).toBe(2048);
      expect(a.fileId).toBe('file-9');
    }
  });

  it('多次 artifact 事件落多卡（幂等无去重语义——每事件一产物）', () => {
    let s = applySseEvent(empty, {
      type: 'artifact_created',
      objectKey: 'u/a.png',
      digest: 'aa',
      filename: 'a.png',
      mime: 'image/png',
      size: 1n,
      fileId: 'f-a',
      origin: 3,
    } as SseEvent);
    s = applySseEvent(s, {
      type: 'artifact_created',
      objectKey: 'u/b.txt',
      digest: 'bb',
      filename: 'b.txt',
      mime: 'text/plain',
      size: 2n,
      fileId: 'f-b',
      origin: 3,
    } as SseEvent);
    expect(s.items.filter((it) => it.kind === 'artifact')).toHaveLength(2);
  });

  it('origin 锚贯通两路（item 331 分流）：实时事件 origin 落卡、回放读 meta.origin、存量缺席 undefined 兜底', () => {
    // 实时：origin 原样落卡（origin 即 TS 契约必填 number——滚动升级窗旧服务端
    // 缺席运行时 undefined，落卡同为 undefined 走兜底全量）
    const live = applySseEvent(empty, {
      type: 'artifact_created',
      objectKey: 'u/p.py',
      digest: 'aa',
      filename: 'p.py',
      mime: 'text/x-python',
      size: 1n,
      fileId: 'f-p',
      origin: 3,
    } as SseEvent);
    const li = live.items[0];
    expect(li?.kind).toBe('artifact');
    if (li?.kind === 'artifact') expect(li.origin).toBe(3);

    // 回放：meta.origin 读出（4=framework 过程）；存量行缺席 → undefined
    const at = (sec: number) => `2026-01-01T00:00:0${sec}Z`;
    const rows = replayToItems([
      {
        ordinal: 1n,
        kind: 'artifact',
        role: 3,
        text: 'p.py',
        meta: {
          fileId: 'f-p',
          digest: 'aa',
          mime: 'text/x-python',
          size: 1,
          path: 'p.py',
          origin: 4,
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(0),
      },
      {
        ordinal: 2n,
        kind: 'artifact',
        role: 3,
        text: 'old.bin',
        meta: { fileId: 'f-o', digest: 'bb', mime: 'application/octet-stream', size: 2, path: 'old.bin' },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(1),
      },
    ] as EventDto[]);
    const arts = rows.filter(
      (r): r is Extract<UiItem, { kind: 'artifact' }> => r.kind === 'artifact',
    );
    expect(arts.map((a) => a.origin)).toEqual([4, undefined]);
  });
});

describe('chatReducer usage_restore 回放用量恢复（审计 P2 销账）', () => {
  it('回放提取的最后一条 USAGE 行注入 state.usage（圆环重进会话可见）', () => {
    const s = chatReducer(empty, { type: 'usage_restore', used: 62000, window: 200000 });
    expect(s.usage).toEqual({ used: 62000, window: 200000, breakdown: [] });
  });

  it('已有 usage 时 restore 覆写（重进会话以持久化快照为准）', () => {
    const s = chatReducer(empty, { type: 'usage_restore', used: 1000, window: 50000 });
    const restored = chatReducer(s, { type: 'usage_restore', used: 62000, window: 200000 });
    expect(restored.usage?.used).toBe(62000);
    expect(restored.usage?.window).toBe(200000);
  });

  it('window 损坏种子（0/负值）不恢复——保持现值（兜底分支 Q2）', () => {
    // 空态：损坏种子保持 null（圆环隐藏——不落 0 窗口的废形态）
    const zero = chatReducer(empty, { type: 'usage_restore', used: 62000, window: 0 });
    expect(zero.usage).toBeNull();
    const negative = chatReducer(empty, { type: 'usage_restore', used: 62000, window: -1 });
    expect(negative.usage).toBeNull();
    // 已有好数据：损坏种子不顶掉（回放序列中损坏行在有效行之后到达的形态）
    const good = chatReducer(empty, { type: 'usage_restore', used: 62000, window: 200000 });
    const poisoned = chatReducer(good, { type: 'usage_restore', used: 99999, window: 0 });
    expect(poisoned.usage).toEqual({ used: 62000, window: 200000, breakdown: [] });
  });
});

describe('chatReducer 队列派发消息项寻址（队列态由 steerQueue 注册表独立持有）', () => {
  it('optimistic_user 支持指定 id，remove_items 精确回收指定消息项（不动其余气泡）', () => {
    let s = chatReducer(empty, { type: 'optimistic_user', id: 'keep-1', text: '首轮提问' });
    s = chatReducer(s, { type: 'optimistic_user', id: 'qb-1', text: '排队第一条' });
    s = chatReducer(s, { type: 'remove_items', ids: ['qb-1'] });
    const texts = s.items.flatMap((it) => (it.kind === 'message' ? [it.text] : []));
    expect(texts).toEqual(['首轮提问']);
    // 不存在 id 幂等
    s = chatReducer(s, { type: 'remove_items', ids: ['missing'] });
    expect(s.items).toHaveLength(1);
  });

  it('steer_accepted 只落 steerNote', () => {
    const s = applySseEvent(empty, { type: 'steer_accepted', note: 'steer s1 已注入' });
    expect(s.steerNote?.text).toBe('steer s1 已注入');
  });
});

describe('用户消息 timestamp（审计 P3 #22：轮次导航 title 时间段数据源）', () => {
  it('optimistic_user 落位携带发送时刻 ISO 8601', () => {
    const s = chatReducer(empty, { type: 'optimistic_user', text: '帮我改代码' });
    const msg = s.items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') {
      expect(typeof msg.timestamp).toBe('string');
      expect(msg.timestamp).not.toBe('');
      // 合法 ISO 时刻（new Date 解析不回 NaN）
      expect(Number.isNaN(new Date(msg.timestamp ?? '').getTime())).toBe(false);
    }
  });

  it('回放 user 行携带落库 createdAt 原值（重进会话轮次时间不丢）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: '回放轮次',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    const items = replayToItems(events);
    const msg = items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') expect(msg.timestamp).toBe('2026-01-01T08:30:00Z');
  });
});

describe('无人值守机制行剥离（追加批 B + R2-I1 校验轮）', () => {
  const directive = [
    '[Unattended continuation] Continue pursuing the following objective until it is complete or the budget is exhausted; do not invent new tasks.',
    'Objective: 测试目标文本',
    'Progress: 320 tokens consumed; 680 tokens of budget remaining',
    'If the objective is already achieved, or you have confirmed it cannot be advanced further with the available tools, you MUST start your final answer with "GOAL_COMPLETE:" followed by a one-sentence summary instead of continuing.',
    'Continue executing.',
  ].join('\n');

  // 校验轮 prompt 夹具（F1 verification_prompt 落库形态——crates/goal lifecycle.rs
  // 同源结构：机制指令 + Objective + Progress 记账 + 上轮摘要 + GOAL_VERDICT 协议段）
  const verification = [
    '[Unattended verification round] Independently review whether the following objective has been achieved. Do NOT execute any new tasks or tool calls; only inspect the session context and the previous round result.',
    'Objective: 测试目标文本',
    'Progress: 480 tokens consumed; 520 tokens of budget remaining',
    'Previous round result: 已完成三个子任务',
    'You MUST start your final answer with either "GOAL_VERDICT: complete" (the objective is achieved, or it is confirmed impossible to advance further with the available tools) or "GOAL_VERDICT: incomplete" (the objective is not yet achieved and can still be advanced), followed by a one-sentence justification.',
  ].join('\n');

  it('指令行剥离出 Objective 目标文本（user 气泡呈现目标而非机制文本）', () => {
    expect(stripUnattendedDirective(directive)).toBe('测试目标文本');
    // 回放侧整链：指令行落库 → user 气泡只显目标文本（机制段不外显）
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: directive,
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    const items = replayToItems(events);
    const msg = items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') {
      expect(msg.text).toBe('测试目标文本');
      expect(msg.text).not.toContain('Unattended continuation');
    }
  });

  it('非指令行原样返回（普通用户输入零影响）', () => {
    expect(stripUnattendedDirective('帮我改代码')).toBe('帮我改代码');
    expect(stripUnattendedDirective('')).toBe('');
  });

  it('多行 objective 跨行捕获（评审 M-2 顺手修）：目标全文呈现非首行截断', () => {
    const multiline = [
      '[Unattended continuation] Continue pursuing the following objective until it is complete or the budget is exhausted; do not invent new tasks.',
      'Objective: 第一行目标：修复构建',
      '第二行目标：回归全量测试',
      'Progress: 320 tokens consumed; 680 tokens of budget remaining',
      'Continue executing.',
    ].join('\n');
    expect(stripUnattendedDirective(multiline)).toBe(
      '第一行目标：修复构建\n第二行目标：回归全量测试',
    );
  });

  it('指令行缺 Objective 段（格式漂移防御）→ 空串整行不渲染，机制文本零泄漏', () => {
    const stripped = stripUnattendedDirective(
      '[Unattended continuation] Continue pursuing the following objective.',
    );
    expect(stripped).toBe('');
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: '[Unattended continuation] Continue pursuing the following objective.',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    expect(replayToItems(events)).toHaveLength(0);
  });

  it('校验轮指令行整行剥离不渲染（R2-I1：Objective 与上一执行轮重复，判定语义由 GOAL_VERDICT 行承载）', () => {
    // 裁量：校验轮是独立判定步骤——复核 prompt 的 Objective 与上一执行轮相同
    // （渲染即重复无新信息），整行剥离走"无可呈现内容不渲染"路径，机制文本零泄漏
    expect(stripUnattendedDirective(verification)).toBe('');
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: verification,
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    expect(replayToItems(events)).toHaveLength(0);
  });
});

describe('GOAL_COMPLETE 协议前缀剥离（评审 I-4：assistant 气泡双通道）', () => {
  const announce = 'GOAL_COMPLETE: 目标已达成，无待办事项';

  it('剥前缀显一句话摘要；非前缀/空串原样（协议字面量保留字零误伤）', () => {
    expect(stripGoalCompletePrefix(announce)).toBe('目标已达成，无待办事项');
    expect(stripGoalCompletePrefix('普通回复正文')).toBe('普通回复正文');
    expect(stripGoalCompletePrefix('GOAL_COMPLETE:')).toBe('');
    expect(stripGoalCompletePrefix('')).toBe('');
    // 前缀非开头的正文提及不剥（避免误吞正文）
    expect(stripGoalCompletePrefix('结论：GOAL_COMPLETE: 不是正文开头')).toBe(
      '结论：GOAL_COMPLETE: 不是正文开头',
    );
  });

  it('协议前缀放宽变体（Q4）：大小写/加粗包裹/前导空白同口径剥，正文提及仍不剥', () => {
    // 小写变体
    expect(stripGoalCompletePrefix('goal_complete: 目标完成')).toBe('目标完成');
    // 大小写混合
    expect(stripGoalCompletePrefix('Goal_Complete: 摘要句')).toBe('摘要句');
    // markdown 加粗包裹（**GOAL_COMPLETE:** 模型不守指令的常见形态）
    expect(stripGoalCompletePrefix('**GOAL_COMPLETE:** 目标已达成')).toBe('目标已达成');
    // 加粗 + 小写 + 前导空白组合
    expect(stripGoalCompletePrefix('  **goal_complete:** 完成')).toBe('完成');
    // 保守边界不变：非开头的变体提及不剥（仍锚定开头，不做全文搜索）
    expect(stripGoalCompletePrefix('结论：**goal_complete:** 非开头')).toBe(
      '结论：**goal_complete:** 非开头',
    );
    // 普通加粗正文不受 pending 误吞影响（失配原样，含前导 **）
    expect(stripGoalCompletePrefix('**重要通知**：内容')).toBe('**重要通知**：内容');
  });

  it('回放通道：宣告轮 assistant 行剥前缀显摘要，机器协议文本零泄漏', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: announce,
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const msg = items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') {
      expect(msg.text).toBe('目标已达成，无待办事项');
      expect(msg.text).not.toContain('GOAL_COMPLETE');
    }
  });

  it('回放通道：纯前缀行（剥后空）不渲染（空气泡守卫）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: 'GOAL_COMPLETE:',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    expect(replayToItems(events)).toHaveLength(0);
  });

  it('流式通道：前缀逐帧成形期间不闪现协议字符，完整命中后剥前缀显摘要', () => {
    // 逐字符 delta 注入宣告轮（前缀跨帧到达——真实流式形态）
    const pieces = ['GOA', 'L_COM', 'PLETE', ': 目', '标已达成'];
    let s = empty;
    for (const piece of pieces) {
      s = applySseEvent(s, { type: 'text_delta', delta: piece });
      const last = s.items[s.items.length - 1];
      // 每一帧都不出现不完整协议字符（待定期隐藏，无 GOA/G 前缀闪现）
      if (last?.kind === 'message') {
        expect(last.text.startsWith('G')).toBe(false);
        expect(last.text).not.toContain('GOAL_');
      }
    }
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('message');
    if (last?.kind === 'message') {
      expect(last.text).toBe(' 目标已达成'.trimStart());
      expect(last.text).not.toContain('GOAL_COMPLETE');
    }
  });

  it('流式通道：普通文本逐帧原样聚合（前缀判定失配零影响）', () => {
    let s = empty;
    for (const piece of ['你', '好', '，世', '界']) {
      s = applySseEvent(s, { type: 'text_delta', delta: piece });
    }
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('message');
    if (last?.kind === 'message') {
      expect(last.text).toBe('你好，世界');
    }
  });

  it('流式通道：首帧即完整前缀+摘要（单帧宣告形态）剥前缀显摘要', () => {
    const s = applySseEvent(empty, { type: 'text_delta', delta: announce });
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('message');
    if (last?.kind === 'message') {
      expect(last.text).toBe('目标已达成，无待办事项');
    }
  });
});

describe('GOAL_VERDICT 协议前缀剥离（R2-I1：校验轮 assistant 气泡双通道）', () => {
  it('剥前缀与判定词显一句话理由；非前缀/空串原样（保留字面量零误伤）', () => {
    expect(stripGoalVerdictPrefix('GOAL_VERDICT: complete 目标已达成，全部子任务通过复核。')).toBe(
      '目标已达成，全部子任务通过复核。',
    );
    expect(stripGoalVerdictPrefix('GOAL_VERDICT: incomplete 还有两个子任务未完成。')).toBe(
      '还有两个子任务未完成。',
    );
    expect(stripGoalVerdictPrefix('GOAL_VERDICT: not_complete 判定词变体随前缀剥')).toBe(
      '判定词变体随前缀剥',
    );
    // 纯判定行（剥后空）——回放经空气泡守卫不渲染
    expect(stripGoalVerdictPrefix('GOAL_VERDICT: complete')).toBe('');
    expect(stripGoalVerdictPrefix('GOAL_VERDICT:')).toBe('');
    // 普通正文原样
    expect(stripGoalVerdictPrefix('普通回复正文')).toBe('普通回复正文');
    expect(stripGoalVerdictPrefix('')).toBe('');
    // 前缀非开头的正文提及不剥（避免误吞正文——保守锚定开头）
    expect(stripGoalVerdictPrefix('结论：GOAL_VERDICT: complete 非开头')).toBe(
      '结论：GOAL_VERDICT: complete 非开头',
    );
  });

  it('放宽变体（与后端 goal_verdict 容错同口径）：大小写/加粗/代码栅栏同剥', () => {
    expect(stripGoalVerdictPrefix('goal_verdict: complete 小写变体')).toBe('小写变体');
    expect(stripGoalVerdictPrefix('Goal_Verdict: Incomplete 大小写混合')).toBe('大小写混合');
    expect(stripGoalVerdictPrefix('**GOAL_VERDICT:** complete 粗体变体')).toBe('粗体变体');
    expect(stripGoalVerdictPrefix('```GOAL_VERDICT: complete 栅栏变体')).toBe('栅栏变体');
    // 判定词后的分隔符（后端分词分隔符族）一并清——理由正文首字符干净呈现
    expect(stripGoalVerdictPrefix('GOAL_VERDICT: complete. 理由紧跟标点')).toBe('理由紧跟标点');
  });

  it('统一入口 stripGoalProtocolPrefix：两族前缀互斥分流（C/V 第 6 字符分叉）', () => {
    expect(stripGoalProtocolPrefix('GOAL_COMPLETE: 宣告摘要')).toBe('宣告摘要');
    expect(stripGoalProtocolPrefix('GOAL_VERDICT: complete 复核理由')).toBe('复核理由');
    // 非前缀文本原样
    expect(stripGoalProtocolPrefix('普通正文')).toBe('普通正文');
  });

  it('回放通道：校验轮 assistant 行剥前缀与判定词显理由，机器协议文本零泄漏', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: 'GOAL_VERDICT: complete 目标已达成，全部子任务通过复核。',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const msg = items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') {
      expect(msg.text).toBe('目标已达成，全部子任务通过复核。');
      expect(msg.text).not.toContain('GOAL_VERDICT');
      expect(msg.text).not.toContain('complete');
    }
  });

  it('回放通道：纯判定行（剥后空）不渲染（空气泡守卫）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 2,
        text: 'GOAL_VERDICT: incomplete',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
    ];
    expect(replayToItems(events)).toHaveLength(0);
  });

  it('回放通道：校验轮整链（user 指令行 + assistant 判定行）——指令行不渲染、判定行只显理由', () => {
    const verification = [
      '[Unattended verification round] Independently review whether the following objective has been achieved.',
      'Objective: 测试目标文本',
      'Progress: 480 tokens consumed',
    ].join('\n');
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'message',
        role: 1,
        text: verification,
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:00Z',
      },
      {
        ordinal: 2n,
        kind: 'message',
        role: 2,
        text: 'GOAL_VERDICT: incomplete 目标尚未达成，还差集成测试。',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:30:05Z',
      },
    ];
    const items = replayToItems(events);
    // user 指令行整行剥离不渲染——只剩 assistant 判定行剥后理由
    expect(items).toHaveLength(1);
    const msg = items[0];
    expect(msg?.kind).toBe('message');
    if (msg?.kind === 'message') {
      expect(msg.role).toBe('assistant');
      expect(msg.text).toBe('目标尚未达成，还差集成测试。');
    }
  });

  it('流式通道：前缀与判定词逐帧成形期间不闪现协议字符，完整命中后剥净显理由', () => {
    // 逐字符 delta 注入校验轮判定（前缀 + 判定词跨帧到达——真实流式形态）
    const pieces = ['GOAL', '_VER', 'DICT', ': comp', 'lete 目标已达成'];
    let s = empty;
    for (const piece of pieces) {
      s = applySseEvent(s, { type: 'text_delta', delta: piece });
      const last = s.items[s.items.length - 1];
      // 每一帧都不出现不完整协议字符/判定词（待定期隐藏，无 GOAL_/comp 闪现）
      if (last?.kind === 'message') {
        expect(last.text.startsWith('G')).toBe(false);
        expect(last.text).not.toContain('GOAL_');
        expect(last.text).not.toContain('comp');
      }
    }
    const last = s.items[s.items.length - 1];
    expect(last?.kind === 'message').toBe(true);
    if (last?.kind === 'message') {
      expect(last.text).toBe('目标已达成');
      expect(last.text).not.toContain('GOAL_VERDICT');
      expect(last.text).not.toContain('complete');
    }
  });

  it('流式通道：普通文本逐帧原样聚合（两族前缀判定失配零影响）', () => {
    let s = empty;
    for (const piece of ['复', '核', '结', '论']) {
      s = applySseEvent(s, { type: 'text_delta', delta: piece });
    }
    const last = s.items[s.items.length - 1];
    if (last?.kind === 'message') expect(last.text).toBe('复核结论');
  });

  it('流式通道：首帧即完整判定行+理由（单帧形态）剥前缀与判定词显理由', () => {
    const s = applySseEvent(empty, {
      type: 'text_delta',
      delta: 'GOAL_VERDICT: incomplete 目标尚未达成，还差集成测试。',
    });
    const last = s.items[s.items.length - 1];
    expect(last?.kind === 'message').toBe(true);
    if (last?.kind === 'message') {
      expect(last.text).toBe('目标尚未达成，还差集成测试。');
    }
  });
});

describe('approve 契约粒度扩展（后端联动批 1）：suggestions 透传与现算兜底', () => {
  it('approval_requested 事件 suggestions 透传进交互卡', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-sug',
      tool: 'shell',
      preview: '{"command":"cargo test --workspace"}',
      suggestions: [
        { tokens: ['cargo', 'test'], runsScripts: true },
        { tokens: ['cargo'], runsScripts: true },
      ],
    });
    const card = s.items.find((it) => it.kind === 'interaction');
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.suggestions).toHaveLength(2);
      expect(card.suggestions?.[0]?.tokens).toEqual(['cargo', 'test']);
      expect(card.suggestions?.[0]?.runsScripts).toBe(true);
    }
  });

  it('回放侧恢复卡无 suggestions 通道时从命令现算兜底（offered-only 呈现面）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'tool_call',
        role: 4,
        text: 'shell',
        meta: { callId: 'call-rp', args: { command: 'cargo test --workspace' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'approval_requested',
        role: 4,
        text: 'shell',
        meta: { functionCallId: 'call-rp', args: { command: 'cargo test --workspace' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:00:01Z',
      },
    ];
    const items = replayToItems(events);
    // 有 tool_call 卡时审批行只补证据（收尾转换生命周期卡）——恢复卡仅在无卡时落
    const card = items.find((it) => it.kind === 'interaction');
    if (card?.kind === 'interaction') {
      expect(card.suggestions?.length).toBeGreaterThan(0);
    }
    // 纯审批行（无 tool 卡）：恢复卡 + 现算建议
    const events2: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'approval_requested',
        role: 4,
        text: 'shell',
        meta: { functionCallId: 'call-rp2', args: { command: 'git status' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:00:01Z',
      },
    ];
    const items2 = replayToItems(events2);
    const card2 = items2[0];
    expect(card2?.kind).toBe('interaction');
    if (card2?.kind === 'interaction') {
      expect(card2.suggestions?.length).toBe(2);
      expect(card2.suggestions?.[0]?.tokens).toEqual(['git', 'status']);
      expect(card2.suggestions?.[0]?.runsScripts).toBe(false);
    }
  });
});

describe('审批超时终态推送（后端联动批 6）：approval_resolved 消费', () => {
  it('exec 超时：交互卡落「审批超时，已自动拒绝」denied 终态 + pendingApproval 清理', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-to',
      tool: 'shell',
      preview: '{"command":"cargo test"}',
      suggestions: [],
    });
    expect(s.pendingApproval?.callId).toBe('call-to');
    s = applySseEvent(s, {
      type: 'approval_resolved',
      functionCallId: 'call-to',
      tool: 'shell',
      outcome: 'timeout',
    });
    const card = s.items.find((it) => it.kind === 'interaction');
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('settled');
      expect(card.decision).toBe('denied');
      expect(card.resultSummary).toBe('审批超时，已自动拒绝');
    }
    expect(s.pendingApproval).toBeNull();
  });

  it('ask 超时：文案分流「等待回答超时，已自动继续」', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      functionCallId: 'call-ask',
      tool: 'ask_user',
      preview: '{"question":"几点开会？"}',
      suggestions: [],
    });
    s = applySseEvent(s, {
      type: 'approval_resolved',
      functionCallId: 'call-ask',
      tool: 'ask_user',
      outcome: 'timeout',
    });
    const card = s.items[0];
    if (card?.kind === 'interaction') {
      expect(card.decision).toBe('denied');
      expect(card.resultSummary).toBe('等待回答超时，已自动继续');
    }
  });

  it('回放侧 approval_resolved 落库行：恢复卡落 denied 终态（刷新后不回退等待态）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'approval_requested',
        role: 4,
        text: 'shell',
        meta: { functionCallId: 'call-rp', args: { command: 'cargo test' } },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:00:00Z',
      },
      {
        ordinal: 2n,
        kind: 'approval_resolved',
        role: 3,
        text: '审批超时，已自动拒绝（timeout auto-deny）',
        meta: { functionCallId: 'call-rp', tool: 'shell', outcome: 'timeout' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:16:00Z',
      },
    ];
    const items = replayToItems(events);
    const card = items[0];
    expect(card?.kind).toBe('interaction');
    if (card?.kind === 'interaction') {
      expect(card.phase).toBe('settled');
      expect(card.decision).toBe('denied');
      expect(card.resultSummary).toContain('审批超时');
    }
  });
});

describe('产物卡回放（后端联动批 4）：artifact 落库行同源', () => {
  it('artifact 落库行回放产物卡（path 末段派生 filename + fileId/mime/size 承载）', () => {
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'artifact',
        role: 3,
        text: 'report.md',
        meta: {
          fileId: 'file-rp',
          digest: 'dd001122',
          mime: 'text/markdown',
          size: 256,
          path: 'docs/report.md',
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T08:00:00Z',
      },
    ];
    const items = replayToItems(events);
    const card = items[0];
    expect(card?.kind).toBe('artifact');
    if (card?.kind === 'artifact') {
      expect(card.filename).toBe('report.md');
      expect(card.fileId).toBe('file-rp');
      expect(card.mime).toBe('text/markdown');
      expect(card.size).toBe(256);
      expect(card.digest).toBe('dd001122');
    }
  });
});

describe('轮次头（Z3 对齐参照实现：run 边界可见性）', () => {
  const ev = (ordinal: number, kind: string, text: string | null, createdAt: string) => ({
    ordinal: BigInt(ordinal),
    kind,
    role: 3,
    text,
    meta: { runId: 'r' },
    inputTokens: null,
    outputTokens: null,
    createdAt,
  });

  it('回放挂起续跑：interrupted(held) 不终结轮次头，resume run_started 复用——一轮一头 done', () => {
    const events: EventDto[] = [
      ev(1, 'run_started', null, '2026-01-01T00:00:00Z'),
      ev(2, 'run_interrupted', '等待审批确认', '2026-01-01T00:00:10Z'),
      ev(3, 'run_started', null, '2026-01-01T00:01:00Z'),
      ev(4, 'run_finished', null, '2026-01-01T00:01:20Z'),
    ];
    const items = replayToItems(events);
    const heads = items.filter((it) => it.kind === 'turn_head');
    expect(heads).toHaveLength(1);
    const head = heads[0];
    if (head?.kind === 'turn_head') {
      expect(head.state).toBe('done');
      // 挂起等待段（00:00:10→00:01:00）不计——时长取 resume 段 20s
      expect(head.durationMs).toBe(20_000);
    }
  });

  it('回放真实中断：轮次头落 interrupted（run 边界可见——中断轮不再与正常轮无别）', () => {
    const events: EventDto[] = [
      ev(1, 'run_started', null, '2026-01-01T00:00:00Z'),
      ev(2, 'run_interrupted', '用户取消', '2026-01-01T00:00:30Z'),
    ];
    const items = replayToItems(events);
    const head = items.find((it) => it.kind === 'turn_head');
    if (head?.kind === 'turn_head') expect(head.state).toBe('interrupted');
  });

  it('回放 run_error：轮次头落 interrupted（已停止档）', () => {
    const events: EventDto[] = [
      ev(1, 'run_started', null, '2026-01-01T00:00:00Z'),
      {
        ordinal: 2n,
        kind: 'run_error',
        role: 3,
        text: '上游超时',
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: '2026-01-01T00:00:05Z',
      },
    ];
    const items = replayToItems(events);
    const head = items.find((it) => it.kind === 'turn_head');
    if (head?.kind === 'turn_head') expect(head.state).toBe('interrupted');
    expect(items.some((it) => it.kind === 'run_error')).toBe(true);
  });

  it('实时挂起续跑：resume run_started 复用 running 头（不重插），run_finished 落 done 时长', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: RUN_HELD_REASON });
    expect(s.items[0]?.kind).toBe('turn_head');
    s = applySseEvent(s, { type: 'run_started', runId: 'r-2' });
    expect(s.items.filter((it) => it.kind === 'turn_head')).toHaveLength(1);
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-2' });
    const head = s.items.find((it) => it.kind === 'turn_head');
    if (head?.kind === 'turn_head') {
      expect(head.state).toBe('done');
      expect(head.durationMs).toBeGreaterThanOrEqual(0);
    }
  });

  it('实时真实中断与 cancel_local 兜底：轮次头落 interrupted（不悬挂 running 假活动）', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'run_interrupted', runId: 'r-1', reason: '用户取消' });
    const head = s.items.find((it) => it.kind === 'turn_head');
    if (head?.kind === 'turn_head') expect(head.state).toBe('interrupted');
    // cancel_local：run_interrupted SSE 丢失场景头同样收敛
    let s2 = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    s2 = chatReducer(s2, { type: 'cancel_local' });
    const head2 = s2.items.find((it) => it.kind === 'turn_head');
    if (head2?.kind === 'turn_head') expect(head2.state).toBe('interrupted');
  });
});

// ---- item 282 C-1：codec functionResponse.inline_data → 截图回放 UI 视图 ----

describe('replayToItems codec inline_data 截图回放（item 282 C-1）', () => {
  /** 120 字节伪 PNG 负载（base64 长度 >100——screenshotImageOf 的阈值）。 */
  const BYTES = Array.from({ length: 120 }, (_, i) => i % 256);
  const EXPECTED_B64 = btoa(String.fromCharCode(...BYTES));
  function codecMeta(parts: JsonValue[]): JsonValue {
    return {
      id: 's:1',
      timestamp: '2026-01-01T00:00:00Z',
      invocation_id: 'inv-1',
      branch: '',
      author: 'model',
      actions: {},
      parts,
      usage: null,
      finish_reason: 'Stop',
      partial: false,
      turn_complete: true,
      llm_request: null,
      long_running_tool_ids: [],
      provider_metadata: {},
    };
  }
  const ev = (
    ordinal: bigint,
    kind: string,
    role: number,
    text: string | null,
    meta: JsonValue,
  ): EventDto => ({
    ordinal,
    kind,
    role,
    text,
    meta,
    inputTokens: null,
    outputTokens: null,
    createdAt: '2026-01-01T00:00:00Z',
  });

  it('仅 codec 行（DF-5 后落库形态）：screenshot 结果卡带 data URL 响应，摘要不含 base64', () => {
    const events: EventDto[] = [
      ev(1n, 'tool_call', 2, null, codecMeta([{ name: 'screenshot', args: {}, id: 'fc-1' }])),
      ev(
        2n,
        'tool_result',
        2,
        null,
        codecMeta([
          {
            functionResponse: {
              name: 'screenshot',
              response: { width: 8, height: 8 },
              inline_data: [{ mime_type: 'image/png', data: BYTES }],
            },
            id: 'fc-1',
          },
        ]),
      ),
    ];
    const items = replayToItems(events);
    expect(items).toHaveLength(1);
    const tool = items[0];
    expect(tool?.kind).toBe('tool');
    if (tool?.kind === 'tool') {
      expect(tool.tool).toBe('screenshot');
      expect(tool.status).toBe('ok');
      const resp = tool.response as Record<string, unknown>;
      // 显示面：与实时 SSE 同形的 {mimeType, base64} + 保留轻量 response 字段
      expect(resp['mimeType']).toBe('image/png');
      expect(resp['base64']).toBe(EXPECTED_B64);
      expect(resp['width']).toBe(8);
      // 摘要是原始轻量 response 派生——不带 base64
      expect(tool.summary).not.toContain(EXPECTED_B64.slice(0, 40));
      expect(tool.summary.length).toBeLessThan(200);
    }
  });

  it('browser_screenshot（response 无 mimeType）：inline_data 注入 mimeType 后仍可出图', () => {
    const events: EventDto[] = [
      ev(1n, 'tool_call', 2, null, codecMeta([{ name: 'browser_screenshot', args: {}, id: 'fc-2' }])),
      ev(
        2n,
        'tool_result',
        2,
        null,
        codecMeta([
          {
            functionResponse: {
              name: 'browser_screenshot',
              response: { path: '.tool-results/s/x.png' },
              inline_data: [{ mime_type: 'image/png', data: BYTES }],
            },
            id: 'fc-2',
          },
        ]),
      ),
    ];
    const items = replayToItems(events);
    const tool = items[0];
    if (tool?.kind === 'tool') {
      expect(tool.status).toBe('ok');
      const resp = tool.response as Record<string, unknown>;
      expect(resp['mimeType']).toBe('image/png');
      expect(typeof resp['base64']).toBe('string');
      // 轻量 response 其它字段保留（摘要/排障用）
      expect(tool.summary).toContain('.tool-results/s/x.png');
      expect(tool.summary).not.toContain(EXPECTED_B64.slice(0, 40));
    }
  });

  it('emitCodecParts result 变体（codec role2 message 行携带 functionResponse）：同样注入 UI 视图', () => {
    const events: EventDto[] = [
      ev(
        1n,
        'message',
        2,
        '',
        codecMeta([
          {
            functionResponse: {
              name: 'screenshot',
              response: { width: 8, height: 8 },
              inline_data: [{ mime_type: 'image/png', data: BYTES }],
            },
            id: 'fc-3',
          },
        ]),
      ),
    ];
    const items = replayToItems(events);
    const tool = items.find((it) => it.kind === 'tool');
    expect(tool?.kind).toBe('tool');
    if (tool?.kind === 'tool') {
      const resp = tool.response as Record<string, unknown>;
      expect(resp['mimeType']).toBe('image/png');
      expect(resp['base64']).toBe(EXPECTED_B64);
    }
  });

  it('无 inline_data 的 codec result：response 原样（不注入 base64/mimeType）', () => {
    const events: EventDto[] = [
      ev(1n, 'tool_call', 2, null, codecMeta([{ name: 'shell', args: {}, id: 'fc-4' }])),
      ev(
        2n,
        'tool_result',
        2,
        null,
        codecMeta([
          { functionResponse: { name: 'shell', response: { exitCode: 0, stdout: 'ok' } }, id: 'fc-4' },
        ]),
      ),
    ];
    const items = replayToItems(events);
    const tool = items[0];
    if (tool?.kind === 'tool') {
      expect(tool.response).toEqual({ exitCode: 0, stdout: 'ok' });
    }
  });
});

// ---- item 282 A-4：turn 产物条 live / replay 两路径同源（数据层沿用 ArtifactItem/ARTIFACT 行） ----
describe('turn 产物条 live 与 replay 同源（item 282 A-4）', () => {
  const norm = (rows: ReturnType<typeof deriveRenderItems>) => {
    const bar = rows.find((r) => r.kind === 'turnArtifacts');
    if (bar?.kind !== 'turnArtifacts') return null;
    return bar.items.map((it) => ({
      filename: it.filename,
      mime: it.mime,
      size: it.size,
      fileId: it.fileId,
    }));
  };

  it('实时 ArtifactCreated ×2（run_finished 后）与回放 ARTIFACT 行 ×2 产出同一产物条', () => {
    // 实时路径：artifact_created SSE 事件落 ArtifactItem（chat.tsx reducer）
    let live = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    live = applySseEvent(live, {
      type: 'artifact_created',
      objectKey: 'uploads/t/u/a.png',
      digest: 'd1',
      filename: 'a.png',
      mime: 'image/png',
      size: 2048n,
      fileId: 'f-a',
      origin: 2,
    } as SseEvent);
    live = applySseEvent(live, {
      type: 'artifact_created',
      objectKey: 'uploads/t/u/report.md',
      digest: 'd2',
      filename: 'report.md',
      mime: 'text/markdown',
      size: 300n,
      fileId: 'f-b',
      origin: 2,
    } as SseEvent);
    live = applySseEvent(live, { type: 'text_delta', delta: '两份产物已生成' } as SseEvent);
    live = applySseEvent(live, { type: 'run_finished', runId: 'r-1' });
    const liveRows = deriveRenderItems(live.items);

    // 回放路径：transcript ARTIFACT 行 meta（{path,digest,mime,size,fileId}）
    const at = (s: number) => `2026-01-01T00:00:0${s}Z`;
    const events: EventDto[] = [
      {
        ordinal: 1n,
        kind: 'run_started',
        role: 3,
        text: null,
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(0),
      },
      {
        ordinal: 2n,
        kind: 'artifact',
        role: 3,
        text: 'out/a.png',
        meta: { fileId: 'f-a', digest: 'd1', mime: 'image/png', size: 2048, path: 'out/a.png', origin: 2 },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(1),
      },
      {
        ordinal: 3n,
        kind: 'artifact',
        role: 3,
        text: 'out/report.md',
        meta: {
          fileId: 'f-b',
          digest: 'd2',
          mime: 'text/markdown',
          size: 300,
          path: 'out/report.md',
          origin: 2,
        },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(2),
      },
      {
        ordinal: 4n,
        kind: 'message',
        role: 2,
        text: '两份产物已生成',
        meta: null,
        inputTokens: null,
        outputTokens: null,
        createdAt: at(3),
      },
      {
        ordinal: 5n,
        kind: 'run_finished',
        role: 3,
        text: null,
        meta: { runId: 'r' },
        inputTokens: null,
        outputTokens: null,
        createdAt: at(4),
      },
    ];
    const replayRows = deriveRenderItems(replayToItems(events));

    const expected = [
      { filename: 'a.png', mime: 'image/png', size: 2048, fileId: 'f-a' },
      { filename: 'report.md', mime: 'text/markdown', size: 300, fileId: 'f-b' },
    ];
    expect(norm(liveRows)).toEqual(expected);
    expect(norm(replayRows)).toEqual(expected);
    // 两路径产物条都落在轮次末尾（操作条之前）
    for (const rows of [liveRows, replayRows]) {
      const keys = rows.map((r) => r.key);
      const barIdx = keys.findIndex((k) => k.endsWith(':artifacts'));
      expect(barIdx).toBeGreaterThan(-1);
      expect(rows[barIdx]?.wrap?.role).toBe('final');
      if (keys[barIdx + 1]?.endsWith(':actions')) expect(barIdx + 1).toBe(keys.length - 1);
    }
  });
});

// ── item 337 B3 游标续拉合并（items_merge：id 命中替换 / callId 命中替换 /
// 其余追加 / turn_head 命中跳过）──
describe('chatReducer items_merge（B3 续拉合并）', () => {
  const base: ChatState = {
    ...empty,
    loaded: true,
    items: [
      { kind: 'message', id: 'o-1', role: 'user', text: '调研一下' },
      { kind: 'tool', id: 't-0-c1', callId: 'c1', tool: 'shell', status: 'unknown', summary: '' },
    ],
  };

  it('id 命中原位替换（tool 占位 unknown → 回执 ok），其余状态零触碰', () => {
    const merged = chatReducer(base, {
      type: 'items_merge',
      items: [
        { kind: 'message', id: 'o-1', role: 'user', text: '调研一下' },
        { kind: 'tool', id: 't-9-c1', callId: 'c1', tool: 'shell', status: 'ok', summary: 'done' },
      ],
    });
    expect(merged.items).toHaveLength(2);
    // callId 命中（id 移位——尾部缓冲增长重放下标变化）原位替换，不追加第二张卡
    expect(merged.items[1]?.kind === 'tool' && merged.items[1].status).toBe('ok');
    expect(merged.loaded).toBe(true);
  });

  it('新 id 追加流尾（notice 轮新行——通知 user 行 + 回复）', () => {
    const merged = chatReducer(base, {
      type: 'items_merge',
      items: [
        {
          kind: 'message',
          id: 'o-2',
          role: 'user',
          text: '[sub-agent 调查员 (sa-1) completed · run r9] 报告全文',
        },
        { kind: 'message', id: 'o-3', role: 'assistant', text: '收到，这是子代理的报告摘要。' },
      ],
    });
    expect(merged.items).toHaveLength(4);
    expect(merged.items[2]?.kind === 'message' && merged.items[2].id).toBe('o-2');
    expect(merged.items[3]?.kind === 'message' && merged.items[3].id).toBe('o-3');
  });

  it('turn_head id 命中跳过（重放头恒 done——不回写实时状态）', () => {
    const live: ChatState = {
      ...base,
      items: [
        ...base.items,
        { kind: 'turn_head', id: 'th-1', state: 'running', startedAt: 1 },
      ],
    };
    const merged = chatReducer(live, {
      type: 'items_merge',
      items: [{ kind: 'turn_head', id: 'th-1', state: 'done', durationMs: 5 }],
    });
    const head = merged.items[2];
    expect(head?.kind === 'turn_head' && head.state).toBe('running');
  });

  it('全量重放同值幂等：同引用项跳过（基线合并零触碰——state 引用不变）', () => {
    const merged = chatReducer(base, {
      type: 'items_merge',
      items: base.items,
    });
    expect(merged).toBe(base);
  });
});
