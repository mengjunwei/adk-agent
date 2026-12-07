// 交互生命周期派生纯函数测试：三态判定 / 回答与决定提取 / 挂起标注 / 恢复卡合成
// / 回放实时同源判定（decisionOfResponse 与 isConfirmationPendingSummary 双通道）。
import { describe, expect, it } from 'vitest';
import {
  decisionOfResponse,
  deniedByText,
  extractPrompt,
  interactionTypeOf,
  isConfirmationPendingSummary,
  parseSummaryResponse,
  withInteractionPending,
} from '@/utils/interaction';
import { ASK_DECLINED_ANSWER } from '@/utils/askCard';
import type { UiItem } from '@/state/chat';

/** 生命周期卡夹具（缺省 settled 已允许 exec 形态）。 */
function card(overrides: Partial<Extract<UiItem, { kind: 'interaction' }>>): Extract<UiItem, { kind: 'interaction' }> {
  return {
    kind: 'interaction',
    id: 'ix-1',
    callId: 'c-1',
    tool: 'shell',
    type: 'exec',
    phase: 'held',
    question: '',
    command: '',
    decision: null,
    answer: '',
    resultSummary: '',
    resultIsError: false,
    ...overrides,
  };
}

describe('interactionTypeOf / extractPrompt', () => {
  it('ask_user → ask；其余 → exec（派生标签「 · 」分段归一）', () => {
    expect(interactionTypeOf('ask_user')).toBe('ask');
    expect(interactionTypeOf('shell')).toBe('exec');
    expect(interactionTypeOf('shell · cargo build')).toBe('exec');
  });

  it('ask 双键提取问题（question 直挂 / questions JSON 串数组取首项）；exec 提取命令', () => {
    expect(extractPrompt('ask_user', '{"question":"几点开会？"}').question).toBe('几点开会？');
    expect(
      extractPrompt('ask_user', '{"questions":"[{\\"question\\": \\"方向？\\", \\"header\\": \\"h\\"}]"}')
        .question,
    ).toBe('方向？');
    expect(extractPrompt('shell', '{"command":"cargo build"}').command).toBe('cargo build');
    expect(extractPrompt('shell', '{"cmd":"ls"}').command).toBe('ls');
    // 非法/空参：空串（展示层回落工具名/preview 兜底）
    expect(extractPrompt('shell', '{}').command).toBe('');
    expect(extractPrompt('shell', undefined).command).toBe('');
    expect(extractPrompt('ask_user', 'plain text').question).toBe('');
  });
});

describe('decisionOfResponse（回放与实时同源判定核心）', () => {
  it('confirmation_pending → pending（未终局，两类行形态覆盖）', () => {
    expect(
      decisionOfResponse('shell', { error: "Tool 'shell' awaiting approval: ", status: 'confirmation_pending' })
        .pending,
    ).toBe(true);
    expect(
      decisionOfResponse('ask_user', {
        error: "Tool 'ask_user' is waiting for the user's reply",
        status: 'confirmation_pending',
      }).pending,
    ).toBe(true);
  });

  it('ask 回答键 → answered（回答文本提取）；占位机器文本视同无文本', () => {
    const d = decisionOfResponse('ask_user', { status: 'ok', answer: 'agent 技术', question: 'x' });
    expect(d.pending).toBe(false);
    expect(d.decision).toBe('answered');
    expect(d.answer).toBe('agent 技术');
    const placeholder = decisionOfResponse('ask_user', {
      status: 'ok',
      answer: 'The user has confirmed',
    });
    expect(placeholder.decision).toBe('answered');
    expect(placeholder.answer).toBe('');
  });

  it('拒绝文案标记 → denied（shell/ask 两码覆盖）', () => {
    expect(
      decisionOfResponse('shell', { error: 'tool.shell.denied: Shell command denied by operator: 危险' })
        .decision,
    ).toBe('denied');
    expect(
      decisionOfResponse('ask_user', { error: 'tool.ask_user.denied: The user declined to answer: x' })
        .decision,
    ).toBe('denied');
  });

  it('前端拒绝固定文案 ok 回执 → denied 灰显（approve 通道无 deny 标记——刷新回放不漂移为已回答）', () => {
    const d = decisionOfResponse('ask_user', {
      status: 'ok',
      answer: ASK_DECLINED_ANSWER,
      question: '继续吗？',
    });
    expect(d.pending).toBe(false);
    expect(d.decision).toBe('denied');
    expect(d.answer).toBe('');
  });

  it('answer 键精确匹配边界：含固定文案子串的自由文本不误判 denied（评审 M-1）', () => {
    // 用户引用该文案提问（自由文本含子串）——answer 键仅全文相等命中
    const quoted = decisionOfResponse('ask_user', {
      status: 'ok',
      answer: `「${ASK_DECLINED_ANSWER}」这句话是什么意思？`,
    });
    expect(quoted.decision).toBe('answered');
    expect(quoted.answer).not.toBe('');
    // 后端 deny 英文标记在 answer 键同为自由文本——deny 文案走 error 键，不误判
    const echoed = decisionOfResponse('ask_user', {
      status: 'ok',
      answer: '请解释 denied by operator 的语义',
    });
    expect(echoed.decision).toBe('answered');
  });

  it('其余终局 → exec allowed / ask answered 无文本；失败响应携带 resultIsError 与摘要', () => {
    const ok = decisionOfResponse('shell', { output: 'a.txt' });
    expect(ok.decision).toBe('allowed');
    expect(ok.resultIsError).toBe(false);
    expect(ok.resultSummary).toContain('a.txt');
    const err = decisionOfResponse('shell', { error: 'tool.invalid_input: command required' });
    expect(err.decision).toBe('allowed'); // 已允许但执行失败——resultIsError 承载红显
    expect(err.resultIsError).toBe(true);
    const ask = decisionOfResponse('ask_user', { status: 'pending', question: 'q' });
    expect(ask.decision).toBe('answered');
    expect(ask.answer).toBe('');
  });
});

describe('isConfirmationPendingSummary / parseSummaryResponse（SSE summary 通道）', () => {
  it('紧凑子串与可解析 JSON 双路径命中挂起；截断 JSON 与普通文本不误判', () => {
    expect(isConfirmationPendingSummary('{"error":"x","status":"confirmation_pending"}')).toBe(true);
    expect(isConfirmationPendingSummary('{"error":"x","status": "confirmation_pending"}')).toBe(true);
    expect(isConfirmationPendingSummary('{"answer":"下午三点","question":"周三几点开会')).toBe(false);
    expect(isConfirmationPendingSummary('写入 3 个文件')).toBe(false);
    expect(parseSummaryResponse('{"output":"done"}')).toEqual({ output: 'done' });
    expect(parseSummaryResponse('{"answer":"截断')).toBeNull();
    expect(parseSummaryResponse('普通文本')).toBeNull();
  });

  it('deniedByText 拒绝标记子串判定（截断 JSON 兜底）', () => {
    expect(deniedByText('tool.shell.denied: Shell command denied by operator: 危险操作')).toBe(true);
    expect(deniedByText('执行输出 a.txt')).toBe(false);
    // 前端拒绝固定文案（approve 通道回执——summary 截断只含文案也识别为拒绝）
    expect(deniedByText('{"status":"ok","answer":"（用户选择不回答此问题）"}')).toBe(true);
  });
});

describe('withInteractionPending（等待表标注 + 恢复卡合成）', () => {
  it('held/unknown 卡命中等待 callId 升级 pending；settled 不升级', () => {
    const items: UiItem[] = [
      card({ id: 'ix-1', callId: 'c-hold', phase: 'held' }),
      card({ id: 'ix-2', callId: 'c-unknown', phase: 'unknown' }),
      card({ id: 'ix-3', callId: 'c-settled', phase: 'settled', decision: 'allowed' }),
    ];
    const out = withInteractionPending(items, new Set(['c-hold', 'c-unknown', 'c-settled']), []);
    if (out[0]?.kind === 'interaction') expect(out[0].phase).toBe('pending');
    if (out[1]?.kind === 'interaction') expect(out[1].phase).toBe('pending');
    if (out[2]?.kind === 'interaction') expect(out[2].phase).toBe('settled');
  });

  it('等待表条目无消息流证据时合成 pending 恢复卡（prompt 从 preview 提取）；同 callId 不重复', () => {
    const items: UiItem[] = [
      card({ id: 'ix-1', callId: 'c-have', phase: 'held' }),
    ];
    const out = withInteractionPending(
      items,
      new Set(['c-have', 'c-missing']),
      [
        { callId: 'c-have', tool: 'shell', preview: '{"command":"echo stale"}' },
        { callId: 'c-missing', tool: 'ask_user', preview: '{"question":"几点开会？"}' },
      ],
    );
    expect(out).toHaveLength(2);
    const restored = out[1];
    expect(restored?.kind).toBe('interaction');
    if (restored?.kind === 'interaction') {
      expect(restored.phase).toBe('pending');
      expect(restored.type).toBe('ask');
      expect(restored.question).toBe('几点开会？');
      expect(restored.id).toBe('restore-c-missing');
    }
  });

  it('空等待表原样返回（held 相位保持中性等待语义）', () => {
    const items: UiItem[] = [card({ phase: 'held' })];
    const out = withInteractionPending(items, new Set<string>(), []);
    expect(out).toEqual(items);
  });
});
