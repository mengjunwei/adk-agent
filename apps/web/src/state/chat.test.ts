// 聊天状态机 reducer 与历史回放映射的纯函数测试。
import { describe, expect, it } from 'vitest';
import { applySseEvent, replayToItems, type ChatState } from '@/state/chat';
import type { EventDto, SseEvent } from '@/api/types';

const empty: ChatState = { items: [], running: false, usage: null, pendingApproval: null };

describe('applySseEvent', () => {
  it('text_delta 追加到同一条流式 assistant 消息', () => {
    let s = empty;
    s = applySseEvent(s, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'text_delta', delta: '你' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '好' } as SseEvent);
    expect(s.items.length).toBe(1);
    const first = s.items[0];
    expect(first?.kind).toBe('message');
    if (first?.kind === 'message') {
      expect(first.role).toBe('assistant');
      expect(first.text).toBe('你好');
      expect(first.streaming).toBe(true);
    }
    expect(s.running).toBe(true);
  });

  it('thinking_delta 累积到 assistant 消息的 thinking 字段', () => {
    let s = applySseEvent(empty, { type: 'thinking_delta', delta: '思考' } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '中' } as SseEvent);
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.thinking).toBe('思考中');
  });

  // 现状对齐：wire 生成物 context_usage 的 used/window 为 bigint（非 brief 假定的 number）
  it('context_usage 记录 usage，run_finished 收敛流式标记与 running', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '答' } as SseEvent);
    s = applySseEvent(s, { type: 'context_usage', used: 120n, window: 200000n });
    expect(s.usage).toEqual({ used: 120n, window: 200000n });
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.running).toBe(false);
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.streaming).toBe(false);
  });

  it('approval_requested 挂起审批卡，审批完成后清除', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      tool: 'shell',
      preview: 'rm -rf /tmp/x 需确认',
    } as SseEvent);
    expect(s.pendingApproval?.runId).toBe('r-1');
    expect(s.pendingApproval?.preview).toBe('rm -rf /tmp/x 需确认');
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.pendingApproval).toBeNull();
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
        ordinal: 2n,
        kind: 'tool_result',
        role: null,
        text: null,
        meta: { callId: 'c-1', tool: 'code_write', summary: '写入完成' },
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
    expect(items[2]?.kind).toBe('message');
  });
});
