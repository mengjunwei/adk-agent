// 交互生命周期卡渲染测试：pending 交互态（ask 结构化表单 / exec 按钮组+记住勾选）、
// settled 摘要态（ask 双段回显 + 拒绝灰显 / exec 已允许已拒绝 + 结果红显）、held/unknown
// 中性态、preview 友好化（原 ApprovalCard 契约全保留 + 结构化表单形态）。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { InteractionCard, formatPreview, resetAskInteractionMemo } from '@/components/InteractionCard';
import { ASK_DECLINED_ANSWER } from '@/utils/askCard';
import type { InteractionItem } from '@/utils/interaction';

// ask 草稿是模块级状态（跨重挂记忆）——用例间清空防互相污染
beforeEach(() => {
  resetAskInteractionMemo();
});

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
    // 后端联动批 1：pending exec 缺省带两档建议（offered-only 呈现面）
    suggestions: [
      { tokens: ['cargo', 'test'], runsScripts: true },
      { tokens: ['cargo'], runsScripts: true },
    ],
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
    // 直点允许不展开面板 = 不记（undefined——本次放行）
    expect(onDecision).toHaveBeenCalledWith(true, undefined);
  });

  it('拒绝回调 false；busy 期双按钮与勾选置灰（防重复提交）', async () => {
    const onDecision = vi.fn();
    const { rerender } = render(
      <InteractionCard item={card({})} busy={false} onDecision={onDecision} />,
    );
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false);
    rerender(<InteractionCard item={card({})} busy onDecision={onDecision} />);
    expect(screen.getByRole('button', { name: '拒绝' })).toBeDisabled();
    expect(screen.getByRole('button', { name: '允许执行' })).toBeDisabled();
    expect(screen.getByTestId('remember-toggle')).toBeDisabled();
  });

  it('面板展开默认选中首条建议；选档+作用域后允许回调携带粒度请求', async () => {
    const onDecision = vi.fn();
    render(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    // 面板收起态不渲染
    expect(screen.queryByTestId('remember-panel')).not.toBeInTheDocument();
    await userEvent.click(screen.getByTestId('remember-toggle'));
    const panel = screen.getByTestId('remember-panel');
    expect(panel).toHaveTextContent('以后自动放行这类命令');
    // 两档建议（词级前缀 + runs_scripts 警示行）
    expect(panel).toHaveTextContent(/cargo test 开头的命令/);
    expect(panel).toHaveTextContent(/cargo 开头的命令/);
    expect(panel).toHaveTextContent(/会执行项目脚本/);
    // 作用域两档（缺省长期）
    expect(panel).toHaveTextContent('长期有效（所有会话）');
    expect(panel).toHaveTextContent('仅本会话');
    // 选第二档（cargo）+ 切会话级 → 允许回调携带 { tokens:['cargo'], scope:'session' }
    const radios = panel.querySelectorAll('input[type="radio"]');
    await userEvent.click(radios[1] ?? panel);
    const scopeRadios = panel.querySelectorAll('input[type="radio"][name^="rs-"]');
    await userEvent.click(scopeRadios[1] ?? panel);
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(onDecision).toHaveBeenCalledWith(true, { tokens: ['cargo'], scope: 'session' });
  });

  it('无建议档（词法失格/denylist/非 shell）不渲染记住入口（offered-only）', () => {
    render(
      <InteractionCard
        item={card({ suggestions: [] })}
        busy={false}
        onDecision={vi.fn()}
      />,
    );
    expect(screen.queryByTestId('remember-toggle')).not.toBeInTheDocument();
    expect(screen.queryByTestId('remember-panel')).not.toBeInTheDocument();
    // 允许/拒绝照常可用
    expect(screen.getByRole('button', { name: '允许执行' })).toBeEnabled();
  });

  it('拒绝方向不携带粒度请求（不记规则）', async () => {
    const onDecision = vi.fn();
    render(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    await userEvent.click(screen.getByTestId('remember-toggle'));
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false);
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

  it('空白文本提交禁用；提交以 trim 后文本回调 onAnswer 且点击即锁卡（原在途置灰升级）', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={askCard} busy={false} onAnswer={onAnswer} />);
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '  下午三点  ');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    // 组装规则（utils/askCard）：仅补充说明 → trim 后文本；opts 未走 declined 方向
    expect(onAnswer).toHaveBeenCalledWith('下午三点', undefined);
    // 提交点击即锁卡：settled 未落期间表单摘除防重挂双表单
    expect(screen.getByTestId('ask-locked')).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '提交回答' })).not.toBeInTheDocument();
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

// 滚入视口断言锚：jsdom 未实现 scrollIntoView——整卡 stub（pending ask 挂卡触发）
beforeAll(() => {
  Element.prototype.scrollIntoView = vi.fn();
});

describe('InteractionCard pending ask 结构化表单', () => {
  // 真机 DB 形态①：questions JSON 串数组（question/header/options[{label,description}]/allow_free_text）
  const structuredArgs =
    '{"questions":"[{\\"question\\": \\"这次调研的重点方向是什么?\\", \\"header\\": \\"调研方向\\", \\"options\\": [{\\"label\\": \\"技术调研\\", \\"description\\": \\"偏底层实现\\"}, {\\"label\\": \\"市场调研\\", \\"description\\": \\"偏用户访谈\\"}], \\"allow_free_text\\": true}]"}';
  const structuredCard = card({
    type: 'ask',
    tool: 'ask_user',
    question: '这次调研的重点方向是什么?',
    args: structuredArgs,
    command: '',
  });

  it('选项 radio 组渲染：label 正文 + description 副文本 + header 标题（真机 DB 形态①）', () => {
    render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(screen.getByText('调研方向')).toBeInTheDocument();
    expect(screen.getByRole('radiogroup', { name: '问题选项' })).toBeInTheDocument();
    expect(screen.getByRole('radio', { name: /技术调研/ })).toBeInTheDocument();
    expect(screen.getByText('偏底层实现')).toBeInTheDocument();
    expect(screen.getByRole('radio', { name: /市场调研/ })).toBeInTheDocument();
  });

  it('radio name 按 callId 区分（防跨卡互斥——同一次提问内单选互斥）', () => {
    const { unmount } = render(
      <InteractionCard item={structuredCard} onAnswer={vi.fn()} />,
    );
    const nameOf = () =>
      (screen.getByRole('radio', { name: /技术调研/ }) as HTMLInputElement).name;
    expect(nameOf()).toBe('ask-c-1');
    unmount();
    render(
      <InteractionCard item={card({ ...structuredCard, id: 'ix-2', callId: 'c-2' })} onAnswer={vi.fn()} />,
    );
    expect(nameOf()).toBe('ask-c-2');
  });

  it('两者皆空禁用提交；选了选项即启用——单选互斥 + 组合文本「label；说明」回调', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={structuredCard} onAnswer={onAnswer} />);
    const submit = screen.getByRole('button', { name: '提交回答' });
    expect(submit).toBeDisabled();
    await userEvent.click(screen.getByRole('radio', { name: /技术调研/ }));
    expect(submit).toBeEnabled();
    expect(screen.getByRole('radio', { name: /市场调研/ })).not.toBeChecked();
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '补充：偏内核');
    await userEvent.click(submit);
    expect(onAnswer).toHaveBeenCalledWith('技术调研；补充：偏内核', undefined);
  });

  it('补充说明优先于所选选项（仅填说明不选也能提交——提交文本为说明本身）', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={structuredCard} onAnswer={onAnswer} />);
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '都不是，用方案 C');
    expect(screen.getByRole('button', { name: '提交回答' })).toBeEnabled();
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    expect(onAnswer).toHaveBeenCalledWith('都不是，用方案 C', undefined);
  });

  it('拒绝回答按钮：固定文案走 ask-answer 通道（declined 标记——调用方 denied 落定）', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={structuredCard} onAnswer={onAnswer} />);
    await userEvent.click(screen.getByRole('button', { name: '拒绝回答' }));
    expect(onAnswer).toHaveBeenCalledWith(ASK_DECLINED_ANSWER, { declined: true });
  });

  it('新提问挂卡滚入视口（block:center smooth——「模型在等回答，用户却在看别处」静默卡死终结）', () => {
    const spy = Element.prototype.scrollIntoView as ReturnType<typeof vi.fn>;
    render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(spy).toHaveBeenCalledWith({ block: 'center', behavior: 'smooth' });
  });

  it('滚离重挂不重播：同 callId 卸载再挂不二次 scrollIntoView（虚拟化 overscan 卸载重挂滚动劫持终结）', () => {
    const spy = Element.prototype.scrollIntoView as ReturnType<typeof vi.fn>;
    const { unmount } = render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(spy).toHaveBeenCalledTimes(1);
    unmount();
    // 虚拟化重挂 = 全新组件实例（实例 ref 失忆）——滚动判定靠模块级 scrolled 标记
    render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it('重挂输入保留：radio 选择与补充说明跨卸载恢复（模块级草稿按 callId 记忆）', async () => {
    const { unmount } = render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    await userEvent.click(screen.getByRole('radio', { name: /市场调研/ }));
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '补充：偏内核');
    unmount();
    render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(screen.getByRole('radio', { name: /市场调研/ })).toBeChecked();
    expect(
      (screen.getByRole('textbox', { name: '回答输入框' }) as HTMLTextAreaElement).value,
    ).toBe('补充：偏内核');
  });

  it('落定清理：settled 删草稿——同 callId 再挂 pending 表单为空（已完成提问不复活旧输入）', async () => {
    const onAnswer = vi.fn(() => Promise.resolve());
    const { rerender, unmount } = render(
      <InteractionCard item={structuredCard} onAnswer={onAnswer} />,
    );
    await userEvent.click(screen.getByRole('radio', { name: /技术调研/ }));
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    rerender(
      <InteractionCard
        item={{ ...structuredCard, phase: 'settled', decision: 'answered', answer: '技术调研' }}
        onAnswer={onAnswer}
      />,
    );
    unmount();
    render(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(screen.getByRole('radio', { name: /技术调研/ })).not.toBeChecked();
    expect(
      (screen.getByRole('textbox', { name: '回答输入框' }) as HTMLTextAreaElement).value,
    ).toBe('');
  });

  it('提交点击即锁卡（表单摘除防重挂双表单）', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(<InteractionCard item={structuredCard} onAnswer={onAnswer} />);
    await userEvent.click(screen.getByRole('radio', { name: /技术调研/ }));
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    expect(screen.getByTestId('ask-locked')).toHaveTextContent('已提交，等待模型继续…');
    expect(screen.queryByRole('radio', { name: /技术调研/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /提交回答|拒绝回答/ })).not.toBeInTheDocument();
  });

  it('提交失败回退可编辑态：锁卡解除 + 用户输入保留（重试不丢原文）', async () => {
    const onAnswer = vi.fn().mockRejectedValue(new Error('网络断开'));
    render(<InteractionCard item={structuredCard} onAnswer={onAnswer} />);
    await userEvent.click(screen.getByRole('radio', { name: /市场调研/ }));
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '补充：偏内核');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => expect(screen.getByText('提交失败，请重试')).toBeInTheDocument());
    expect(screen.queryByTestId('ask-locked')).not.toBeInTheDocument();
    expect(screen.getByRole('radio', { name: /市场调研/ })).toBeChecked();
    expect(
      (screen.getByRole('textbox', { name: '回答输入框' }) as HTMLTextAreaElement).value,
    ).toBe('补充：偏内核');
    expect(screen.getByRole('button', { name: '提交回答' })).toBeEnabled();
  });

  it('placeholder 双文案：allow_free_text=false → 补充说明；true+选项 → 回答优先措辞', () => {
    const noFree = card({
      type: 'ask',
      tool: 'ask_user',
      question: '只许选',
      args:
        '{"questions":"[{\\"question\\": \\"只许选\\", \\"options\\": [\\"甲\\", \\"乙\\"], \\"allow_free_text\\": false}]"}',
      command: '',
    });
    const { rerender } = render(<InteractionCard item={noFree} onAnswer={vi.fn()} />);
    expect(
      screen.getByRole('textbox', { name: '回答输入框' }).getAttribute('placeholder'),
    ).toContain('补充说明（可选，填写则优先于所选选项）');
    rerender(<InteractionCard item={structuredCard} onAnswer={vi.fn()} />);
    expect(
      screen.getByRole('textbox', { name: '回答输入框' }).getAttribute('placeholder'),
    ).toContain('输入你的回答（优先于所选选项）');
  });

  it('无选项卡（实时 preview 单问形态）：纯回答框无 radio 组；placeholder 去选项措辞', () => {
    render(
      <InteractionCard
        item={card({ type: 'ask', tool: 'ask_user', question: '周三几点开会？', args: '{"question":"周三几点开会？"}', command: '' })}
        onAnswer={vi.fn()}
      />,
    );
    expect(screen.queryByRole('radiogroup', { name: '问题选项' })).not.toBeInTheDocument();
    expect(
      screen.getByRole('textbox', { name: '回答输入框' }).getAttribute('placeholder'),
    ).toBe('输入你的回答…');
  });

  it('多问队列顺序渲染（一次调用多问——每问序号行）', () => {
    render(
      <InteractionCard
        item={card({
          type: 'ask',
          tool: 'ask_user',
          question: '第一问',
          args: '{"questions":"[{\\"question\\": \\"第一问\\"},{\\"question\\": \\"第二问\\"}]"}',
          command: '',
        })}
        onAnswer={vi.fn()}
      />,
    );
    expect(screen.getByText('1. 第一问')).toBeInTheDocument();
    expect(screen.getByText('2. 第二问')).toBeInTheDocument();
  });
});

describe('InteractionCard settled 摘要态（生命周期回显）', () => {  it('ask settled：问题 → 回答双段卡（答案回显）', () => {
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

  it('ask settled denied：拒绝灰显「已拒绝回答」（label 未回答 + muted——回放 DENY 标记与前端拒绝同口径）', () => {
    render(
      <InteractionCard
        item={card({
          type: 'ask',
          tool: 'ask_user',
          phase: 'settled',
          decision: 'denied',
          question: '继续吗？',
          answer: '',
          command: '',
        })}
      />,
    );
    const answer = screen.getByTestId('interaction-answer');
    expect(answer).toHaveTextContent('已拒绝回答');
    expect(answer.className).toContain('text-[var(--muted)]');
    expect(screen.getByText('未回答')).toBeInTheDocument();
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
  it('held 孤儿等待态：中性药丸按形态分流（exec=等待审批 / ask=等待用户回答）', () => {
    const { rerender } = render(
      <InteractionCard item={card({ phase: 'held', decision: null })} />,
    );
    // 默认 exec（shell）——等待审批
    expect(screen.getByTestId('interaction-pill')).toHaveTextContent('等待审批');
    expect(screen.queryByRole('button', { name: /允许|拒绝/ })).not.toBeInTheDocument();
    // ask——等待用户回答（原措辞保留在 ask 形态）
    rerender(
      <InteractionCard
        item={card({ phase: 'held', decision: null, type: 'ask', tool: 'ask_user' })}
      />,
    );
    expect(screen.getByTestId('interaction-pill')).toHaveTextContent('等待用户回答');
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
  it('ask questions 多问队列顺序渲染（每问序号行——单问不挂序号）', () => {
    expect(
      formatPreview(
        'ask_user',
        '{"questions":"[{\\"question\\": \\"第一问\\"},{\\"question\\": \\"第二问\\"}]"}',
      ),
    ).toBe('1. 第一问\n2. 第二问');
  });
  it('shell 提取命令原文（命令：前缀）与非 JSON 原样透传（plain text preview 兼容）', () => {
    expect(formatPreview('shell', '{"command":"cd"}')).toBe('命令：cd');
    expect(formatPreview('shell', '危险命令')).toBe('危险命令');
    // 空对象（模型侧参数缺失）：给人话不给 {}
    expect(formatPreview('shell', '{}')).toContain('命令为空');
  });
});


describe('InteractionCard 审批键盘导航（Z7 对齐参照实现）', () => {
  it('数字键 1 拒绝 / 2 允许执行（直选即提交），提示行常驻', async () => {
    const onDecision = vi.fn();
    render(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    // 提示行常驻（键盘图标 + 文案）
    expect(screen.getByTestId('kbd-hint')).toHaveTextContent(
      '数字键 1 拒绝 · 2 允许执行 · Enter 确认允许',
    );
    const root = screen.getByTestId('interaction-card');
    fireEvent.keyDown(root, { key: '1' });
    expect(onDecision).toHaveBeenCalledWith(false, undefined);
    fireEvent.keyDown(root, { key: '2' });
    expect(onDecision).toHaveBeenLastCalledWith(true, undefined);
  });

  it('Enter 确认允许；busy 期数字/Enter 不触发', () => {
    const onDecision = vi.fn();
    const { rerender } = render(
      <InteractionCard item={card({})} busy onDecision={onDecision} />,
    );
    const root = screen.getByTestId('interaction-card');
    fireEvent.keyDown(root, { key: '2' });
    fireEvent.keyDown(root, { key: 'Enter' });
    expect(onDecision).not.toHaveBeenCalled();
    rerender(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    fireEvent.keyDown(root, { key: 'Enter' });
    expect(onDecision).toHaveBeenCalledWith(true, undefined);
  });

  it('按钮聚焦时键事件交还原生语义（数字直选/Enter 不劫持防双发）；方向键移焦', () => {
    const onDecision = vi.fn();
    render(<InteractionCard item={card({})} busy={false} onDecision={onDecision} />);
    const root = screen.getByTestId('interaction-card');
    // 焦点落在允许按钮上（target=button）：容器 handler 跳过
    fireEvent.keyDown(screen.getByRole('button', { name: '允许执行' }), { key: '2' });
    expect(onDecision).not.toHaveBeenCalled();
    // 方向键移焦（容器级）：ArrowRight → 允许钮获得焦点；ArrowLeft → 拒绝钮
    fireEvent.keyDown(root, { key: 'ArrowRight' });
    expect(screen.getByRole('button', { name: '允许执行' })).toHaveFocus();
    fireEvent.keyDown(root, { key: 'ArrowLeft' });
    expect(screen.getByRole('button', { name: '拒绝' })).toHaveFocus();
  });

  it('ask 卡数字直选选项（radio 置位不提交）+ Enter 提交所选', async () => {
    resetAskInteractionMemo();
    const onAnswer = vi.fn(async () => {});
    render(
      <InteractionCard
        item={card({
          tool: 'ask_user',
          type: 'ask',
          args: '{"questions":"[{\\"question\\": \\"继续吗?\\", \\"options\\": [{\\"label\\": \\"继续\\"},{\\"label\\": \\"停止\\"}]}]"}',
        })}
        busy={false}
        onAnswer={onAnswer}
      />,
    );
    expect(screen.getByTestId('kbd-hint')).toHaveTextContent('数字键 1-2 选选项 · Enter 提交回答');
    const root = screen.getByTestId('interaction-card');
    // 数字 2 直选「停止」（radio 置位，不提交——可继续补充说明）
    fireEvent.keyDown(root, { key: '2' });
    const radios = root.querySelectorAll('input[type="radio"]');
    expect((radios[1] as HTMLInputElement).checked).toBe(true);
    expect(onAnswer).not.toHaveBeenCalled();
    // Enter 提交所选（提交按钮此前 disabled——置位后启用，Enter 走 submitAsk）
    fireEvent.keyDown(root, { key: 'Enter' });
    await waitFor(() => expect(onAnswer).toHaveBeenCalledWith('停止', undefined));
  });

  it('ask 卡 textarea 聚焦输入中：键事件不劫持（回答输入自由）', async () => {
    resetAskInteractionMemo();
    const onAnswer = vi.fn(async () => {});
    render(
      <InteractionCard
        item={card({
          tool: 'ask_user',
          type: 'ask',
          args: '{"questions":"[{\\"question\\": \\"继续吗?\\"}]"}',
        })}
        busy={false}
        onAnswer={onAnswer}
      />,
    );
    const box = screen.getByRole('textbox', { name: '回答输入框' });
    fireEvent.keyDown(box, { key: '1' });
    fireEvent.keyDown(box, { key: 'Enter' });
    expect(onAnswer).not.toHaveBeenCalled();
  });
});
