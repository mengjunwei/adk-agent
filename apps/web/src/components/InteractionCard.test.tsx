// 交互生命周期卡渲染测试：pending 交互态（ask 输入框 / exec 按钮组+记住勾选）、
// settled 摘要态（ask 双段回显 / exec 已允许已拒绝 + 结果红显）、held/unknown 中性
// 态、preview 友好化（原 ApprovalCard 契约全保留）。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { InteractionCard, formatPreview } from '@/components/InteractionCard';
import type { InteractionItem } from '@/utils/interaction';

/** 生命周期卡夹具（缺省 pending exec 形态）。 */
function card(overrides: Partial<InteractionItem>): InteractionItem {
  return {
    kind: 'interaction',
    id: 'ix-1',
    callId: 'c-1',
    tool: 'shell',
    type: 'exec',
    phase: 'pending',
    question: '',
    command: 'rm -rf /tmp/x',
    decision: null,
    answer: '',
    resultSummary: '',
    resultIsError: false,
    ...overrides,
  };
}

describe('InteractionCard pending exec（原 ApprovalCard 能力面）', () => {
  it('命令原文展示 + 拒绝/允许按钮回调（remember 默认 false）', async () => {
    const onDecision = vi.fn();
    render(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    expect(screen.getByText('rm -rf /tmp/x')).toBeInTheDocument();
    expect(screen.getByTestId('interaction-card')).toHaveAttribute('data-phase', 'pending');
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(onDecision).toHaveBeenCalledWith(true, false);
  });

  it('拒绝回调 false；busy 期双按钮与勾选置灰（防重复提交）', async () => {
    const onDecision = vi.fn();
    const { rerender } = render(
      <InteractionCard item={card({})} busy={false} onDecision={onDecision} />,
    );
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false, false);
    rerender(<InteractionCard item={card({})} busy onDecision={onDecision} />);
    expect(screen.getByRole('button', { name: '拒绝' })).toBeDisabled();
    expect(screen.getByRole('button', { name: '允许执行' })).toBeDisabled();
    expect(screen.getByRole('checkbox', { name: /记住该规则/ })).toBeDisabled();
  });

  it('"记住该规则"默认不勾；勾选后允许回调 remember=true；拒绝方向同透传', async () => {
    const onDecision = vi.fn();
    const { rerender } = render(
      <InteractionCard item={card({})} busy={false} onDecision={onDecision} />,
    );
    const box = screen.getByRole('checkbox', { name: /记住该规则/ });
    expect(box).not.toBeChecked();
    await userEvent.click(box);
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(onDecision).toHaveBeenCalledWith(true, true);
    // 拒绝方向同样携带勾选态（后端忽略，形态透传）——独立实例（key 换挂强制
    // 重挂：勾选是组件内部态，同位 rerender 会残留）
    rerender(
      <InteractionCard
        key="second"
        item={card({ id: 'ix-2', callId: 'c-2' })}
        busy={false}
        onDecision={onDecision}
      />,
    );
    await userEvent.click(screen.getByRole('checkbox', { name: /记住该规则/ }));
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false, true);
  });

  it('按钮挂 apv-btn deny/allow 状态类（样式契约锚点）', () => {
    render(<InteractionCard item={card({})} busy={false} onDecision={vi.fn()} />);
    expect(screen.getByRole('button', { name: '拒绝' }).className).toContain('apv-btn deny');
    expect(screen.getByRole('button', { name: '允许执行' }).className).toContain('apv-btn allow');
  });
});

describe('InteractionCard pending ask（原 ApprovalCard ask 形态）', () => {
  const askCard = card({
    type: 'ask',
    tool: 'ask_user',
    question: '周三几点开会？',
    command: '',
  });

  it('ask 卡渲染问题正文 + 多行回答输入 + 提交按钮，不渲染允许/拒绝/记住规则', () => {
    render(<InteractionCard item={askCard} busy={false} onDecision={vi.fn()} onAnswer={vi.fn()} />);
    expect(screen.getByText('周三几点开会？')).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '提交回答' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '允许执行' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '拒绝' })).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: /记住该规则/ })).not.toBeInTheDocument();
  });

  it('空白文本提交禁用；提交以 trim 后文本回调 onAnswer 且在途置灰', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={askCard} busy={false} onAnswer={onAnswer} />);
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '  下午三点  ');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    expect(onAnswer).toHaveBeenCalledWith('下午三点');
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeDisabled();
  });

  it('提交失败回退可编辑态并提示（错误不吞——网络类错误与 4101 幂等落定分流）', async () => {
    const onAnswer = vi.fn().mockRejectedValue(new Error('网络断开'));
    render(<InteractionCard item={askCard} busy={false} onAnswer={onAnswer} />);
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => expect(screen.getByText('提交失败，请重试')).toBeInTheDocument());
    expect(screen.getByRole('button', { name: '提交回答' })).toBeEnabled();
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeEnabled();
  });

  it('非 ask 类（exec pending）不渲染回答输入（模式分流回归锚点）', () => {
    render(<InteractionCard item={card({})} busy={false} onDecision={vi.fn()} onAnswer={vi.fn()} />);
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: '允许执行' })).toBeInTheDocument();
  });
});

describe('InteractionCard settled 摘要态（生命周期回显）', () => {
  it('ask settled：问题 → 回答双段卡（答案回显）', () => {
    render(
      <InteractionCard
        item={card({
          type: 'ask',
          tool: 'ask_user',
          phase: 'settled',
          decision: 'answered',
          question: '周三几点开会？',
          answer: '下午三点',
          command: '',
        })}
      />,
    );
    expect(screen.getByTestId('interaction-card')).toHaveAttribute('data-phase', 'settled');
    expect(screen.getByText('周三几点开会？')).toBeInTheDocument();
    expect(screen.getByTestId('interaction-answer')).toHaveTextContent('下午三点');
    expect(screen.queryByRole('button', { name: /提交|允许|拒绝/ })).not.toBeInTheDocument();
  });

  it('ask settled 无回答文本落"已回答"（transcript 无文本口径）', () => {
    render(
      <InteractionCard
        item={card({
          type: 'ask',
          tool: 'ask_user',
          phase: 'settled',
          decision: 'answered',
          question: '继续吗？',
          answer: '',
          command: '',
        })}
      />,
    );
    expect(screen.getByTestId('interaction-answer')).toHaveTextContent('已回答');
  });

  it('exec settled allowed：命令单行 + 已允许药丸 + 输出摘要（中性色）', () => {
    render(
      <InteractionCard
        item={card({ phase: 'settled', decision: 'allowed', resultSummary: '{"output":"a.txt"}' })}
      />,
    );
    expect(screen.getByText('已允许')).toBeInTheDocument();
    expect(screen.getByTestId('interaction-command')).toHaveTextContent('rm -rf /tmp/x');
    expect(screen.getByTestId('interaction-result')).toHaveTextContent('a.txt');
    expect(screen.queryByRole('button', { name: /允许执行/ })).not.toBeInTheDocument();
  });

  it('exec settled allowed 但执行失败：结果详情红显（真失败不被"已允许"吞掉）', () => {
    render(
      <InteractionCard
        item={card({
          phase: 'settled',
          decision: 'allowed',
          resultSummary: 'tool.invalid_input: "command" is required',
          resultIsError: true,
        })}
      />,
    );
    const result = screen.getByTestId('interaction-result');
    expect(result).toHaveTextContent('invalid_input');
    expect(result.className).toContain('text-[var(--error)]');
  });

  it('exec settled denied：已拒绝红药丸 + 拒绝原因摘要', () => {
    render(
      <InteractionCard
        item={card({
          phase: 'settled',
          decision: 'denied',
          resultSummary: 'tool.shell.denied: Shell command denied by operator: 危险',
          resultIsError: true,
        })}
      />,
    );
    expect(screen.getByText('已拒绝')).toBeInTheDocument();
    expect(screen.getByTestId('interaction-result')).toHaveTextContent('危险');
  });
});

describe('InteractionCard held / unknown 中性态', () => {
  it('held 孤儿等待态：中性"等待用户回答"药丸（非交互）', () => {
    render(<InteractionCard item={card({ phase: 'held', decision: null })} />);
    expect(screen.getByTestId('interaction-pill')).toHaveTextContent('等待用户回答');
    expect(screen.queryByRole('button', { name: /允许|拒绝/ })).not.toBeInTheDocument();
  });

  it('unknown 审批行孤儿态：灰色"审批已处理"药丸（非交互）', () => {
    render(<InteractionCard item={card({ phase: 'unknown', decision: null })} />);
    expect(screen.getByTestId('interaction-pill')).toHaveTextContent('审批已处理');
    expect(screen.queryByRole('button', { name: /允许|拒绝/ })).not.toBeInTheDocument();
  });

  it('pending ask 挂 role=alert（可及性——等待用户输入语义），settled 不挂', () => {
    const { rerender } = render(<InteractionCard item={card({ phase: 'pending' })} />);
    expect(screen.getAllByRole('alert').length).toBeGreaterThan(0);
    rerender(<InteractionCard item={card({ phase: 'settled', decision: 'allowed' })} />);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('preview 友好化（原 ApprovalCard 契约保留，流程测试用户反馈）', () => {
  it('ask 提取 question 文本展示（不直显原始 JSON）', () => {
    expect(formatPreview('ask_user', '{"question":"周三几点开会？"}')).toBe('周三几点开会？');
  });
  it('ask 空 question 落兜底文案（模型未附带问题文本也可回答）', () => {
    expect(formatPreview('ask_user', '{"question":""}')).toContain('模型未附带问题文本');
  });
  it('ask questions JSON 串数组形态取首项 question（真机 01a24dcf 行 13 形态）', () => {
    expect(
      formatPreview(
        'ask_user',
        '{"questions":"[{\\"question\\": \\"这次调研的重点方向是什么?\\", \\"header\\": \\"调研方向\\"}]"}',
      ),
    ).toBe('这次调研的重点方向是什么?');
  });
  it('shell 提取命令原文（命令：前缀）与非 JSON 原样透传（plain text preview 兼容）', () => {
    expect(formatPreview('shell', '{"command":"cd"}')).toBe('命令：cd');
    expect(formatPreview('shell', '危险命令')).toBe('危险命令');
    // 空对象（模型侧参数缺失）：给人话不给 {}
    expect(formatPreview('shell', '{}')).toContain('命令为空');
  });
});
