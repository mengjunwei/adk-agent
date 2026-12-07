// 回放行双形态解析纯函数测试（codec RowMeta / 业务行窄 meta 逐函数覆盖）。
import { describe, expect, it } from 'vitest';
import {
  businessCallIdOf,
  codecCallsOf,
  codecResultsOf,
  codecThinkingOf,
  deriveResultSummary,
  deriveToolLabel,
  extractAskQuestion,
  isCodecRowMeta,
  isErrorResponse,
  isPlaceholderConfirmation,
  modelSwitchOf,
} from '@/utils/replayRows';

/** codec RowMeta 最小夹具（actions 对象键是识别锚，parts 承载 FunctionCall/Response）。 */
function rowMeta(parts: unknown[]): Record<string, unknown> {
  return {
    id: 's:1',
    timestamp: '2026-01-01T00:00:00Z',
    invocation_id: 'inv-1',
    branch: '',
    author: 'model',
    actions: {},
    parts,
    usage: null,
    finish_reason: null,
    partial: false,
    turn_complete: true,
    llm_request: null,
    long_running_tool_ids: [],
    provider_metadata: {},
  };
}

describe('isCodecRowMeta 形态识别', () => {
  it('有 actions 对象键=codec 行（真机证据口径）；业务行/标量/null=否', () => {
    expect(isCodecRowMeta(rowMeta([]))).toBe(true);
    // 无 parts 但有 actions 的 RowMeta 残缺行仍按 codec 口径分流
    expect(isCodecRowMeta({ actions: {} })).toBe(true);
    expect(isCodecRowMeta({ callId: 'c-1', args: {} })).toBe(false);
    expect(isCodecRowMeta({ runId: 'r' })).toBe(false);
    expect(isCodecRowMeta(null)).toBe(false);
    expect(isCodecRowMeta('str')).toBe(false);
    expect(isCodecRowMeta({ parts: 'not-array' })).toBe(false);
  });
});

describe('codecCallsOf FunctionCall 提取', () => {
  it('平铺 {name,args,id} 拆出调用；id 缺失回退工具名（translate.rs 口径）', () => {
    const calls = codecCallsOf(
      rowMeta([
        { name: 'shell', args: { command: 'ls' }, id: 'fc-1' },
        { name: 'read_file', args: { path: 'a.rs' } },
      ]),
    );
    expect(calls).toHaveLength(2);
    expect(calls[0]).toEqual({ callId: 'fc-1', name: 'shell', argsText: '{"command":"ls"}' });
    expect(calls[1]?.callId).toBe('read_file');
    expect(calls[1]?.name).toBe('read_file');
  });
  it('Thinking/Text part 不误收；非对象 meta 空', () => {
    expect(codecCallsOf(rowMeta([{ thinking: 'x' }, { text: 'y' }]))).toEqual([]);
    expect(codecCallsOf(null)).toEqual([]);
    expect(codecCallsOf({ callId: 'c' })).toEqual([]);
  });
});

describe('codecResultsOf FunctionResponse 提取', () => {
  it('camelCase functionResponse 包裹拆出结果', () => {
    const results = codecResultsOf(
      rowMeta([
        { functionResponse: { name: 'shell', response: { error: 'boom' } }, id: 'fc-1' },
        { functionResponse: { name: 'read_file', response: { text: 'ok' } } },
      ]),
    );
    expect(results).toHaveLength(2);
    expect(results[0]?.callId).toBe('fc-1');
    expect(results[0]?.response).toEqual({ error: 'boom' });
    expect(results[1]?.callId).toBe('read_file');
  });
});

describe('codecThinkingOf thinking 文本提取', () => {
  it('多 thinking part 拼接，其他 part 忽略', () => {
    expect(codecThinkingOf(rowMeta([{ thinking: 'a' }, { text: 'x' }, { thinking: 'b' }]))).toBe(
      'a\nb',
    );
    expect(codecThinkingOf({ callId: 'c' })).toBe('');
  });
});

describe('businessCallIdOf 业务行识别', () => {
  it('callId 字符串键返回，缺失/null 返回 null', () => {
    expect(businessCallIdOf({ callId: 'c-9', args: {} })).toBe('c-9');
    expect(businessCallIdOf({ callId: '' })).toBeNull();
    expect(businessCallIdOf(rowMeta([]))).toBeNull();
    expect(businessCallIdOf(null)).toBeNull();
  });
});

describe('deriveToolLabel 空名派生', () => {
  it('command → shell 标签；path → 文件操作；pattern → 搜索；全空 → unknown', () => {
    expect(deriveToolLabel('', '{"command":"cargo test"}')).toBe('shell · cargo test');
    expect(deriveToolLabel('', '{"path":"src/lib.rs"}')).toBe('文件操作 · src/lib.rs');
    expect(deriveToolLabel('', '{"file_path":"a/b.txt"}')).toBe('文件操作 · a/b.txt');
    expect(deriveToolLabel('', '{"pattern":"TODO"}')).toBe('搜索 · TODO');
    expect(deriveToolLabel('', '')).toBe('unknown');
    expect(deriveToolLabel('', '{"unknown_key":1}')).toBe('unknown');
    expect(deriveToolLabel('shell', '')).toBe('shell');
  });
});

describe('deriveResultSummary / isErrorResponse', () => {
  it('error 文本优先；对象 pretty JSON 截断；标量 String；空内容空串', () => {
    // 真实输出提取（真机 01a24dcf：response {"matches":[]} 可见）
    expect(deriveResultSummary({ error: '磁盘已满' })).toBe('磁盘已满');
    expect(deriveResultSummary({ matches: [] })).toBe('{\n  "matches": []\n}');
    expect(deriveResultSummary({ output: 'x' })).toBe('{\n  "output": "x"\n}');
    expect(deriveResultSummary(null)).toBe('');
    expect(deriveResultSummary(undefined)).toBe('');
    expect(deriveResultSummary('纯文本输出')).toBe('纯文本输出');
    expect(deriveResultSummary(42)).toBe('42');
  });
  it('isErrorResponse 对齐 translate.rs：带 error 键即失败', () => {
    expect(isErrorResponse({ error: 'x' })).toBe(true);
    expect(isErrorResponse({ error: null })).toBe(false);
    expect(isErrorResponse({ ok: true })).toBe(false);
    expect(isErrorResponse(null)).toBe(false);
  });
});

describe('extractAskQuestion ask 入参双键提取', () => {
  it('questions JSON 串数组取首项 question（真机行 13 形态）', () => {
    const args = {
      questions:
        '[{"question": "这次调研的重点方向是什么?", "header": "调研方向", "options": []}]',
    };
    expect(extractAskQuestion(args)).toBe('这次调研的重点方向是什么?');
  });
  it('question 直挂字符串（真机行 19 形态）；空串/缺失回落空', () => {
    expect(extractAskQuestion({ question: '直接问题' })).toBe('直接问题');
    expect(extractAskQuestion({ question: '' })).toBe('');
    expect(extractAskQuestion({})).toBe('');
    expect(extractAskQuestion(null)).toBe('');
  });
  it('questions 非法 JSON/空数组回落空串', () => {
    expect(extractAskQuestion({ questions: 'not-json' })).toBe('');
    expect(extractAskQuestion({ questions: '[]' })).toBe('');
    expect(extractAskQuestion({ questions: '[{"header": "无问题键"}]' })).toBe('');
  });
});

describe('isPlaceholderConfirmation 占位句判定', () => {
  it('"Tool confirmation required" 开头命中，业务行不误伤', () => {
    expect(isPlaceholderConfirmation("Tool confirmation required for 'ask_user'. Provide approve/deny.")).toBe(true);
    expect(isPlaceholderConfirmation('Tool confirmation required')).toBe(true);
    expect(isPlaceholderConfirmation('Tool confirmation')).toBe(false);
    expect(isPlaceholderConfirmation('ask_user')).toBe(false);
    expect(isPlaceholderConfirmation('')).toBe(false);
    expect(isPlaceholderConfirmation(null)).toBe(false);
  });
});

describe('modelSwitchOf from/to 解析', () => {
  it('meta {from,to} 优先；text "A -> B" 兜底；均无返回 null', () => {
    expect(modelSwitchOf({ from: 'a', to: 'b' }, null)).toEqual({ from: 'a', to: 'b' });
    expect(modelSwitchOf(null, 'gpt-x -> claude-y')).toEqual({ from: 'gpt-x', to: 'claude-y' });
    expect(modelSwitchOf(null, 'gpt-x → claude-y')).toEqual({ from: 'gpt-x', to: 'claude-y' });
    expect(modelSwitchOf(null, '')).toBeNull();
    expect(modelSwitchOf({}, null)).toBeNull();
    // 单侧信息给 ? 补位
    expect(modelSwitchOf({ from: 'a' }, null)).toEqual({ from: 'a', to: '?' });
  });
});
