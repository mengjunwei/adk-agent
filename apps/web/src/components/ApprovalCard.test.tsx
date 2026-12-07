import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApprovalCard } from '@/components/ApprovalCard';

describe('ApprovalCard', () => {
  const approval = {
    runId: 'r-1',
    callId: 'call-1',
    tool: 'shell',
    preview: 'rm -rf build 需确认',
  };
  it('展示工具与预览，点击允许回调 true', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    expect(screen.getByText(/rm -rf build 需确认/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(onDecision).toHaveBeenCalledWith(true, false);
  });
  it('点击拒绝回调 false 且决策后按钮禁用', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false, false);
    expect(screen.getByRole('button', { name: '允许执行' })).toBeDisabled();
  });
  it('决策后进入已处理态反馈文案，按钮组挂 apv-btn 状态类（deny/allow）', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    expect(screen.getByRole('button', { name: '拒绝' }).className).toContain('apv-btn deny');
    expect(screen.getByRole('button', { name: '允许执行' }).className).toContain('apv-btn allow');
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(screen.getByText('已允许，等待执行继续…')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '拒绝' })).toBeDisabled();
  });
  it('busy 期双按钮置灰（提交中防重复提交）', () => {
    render(<ApprovalCard approval={approval} busy onDecision={vi.fn()} />);
    expect(screen.getByRole('button', { name: '拒绝' })).toBeDisabled();
    expect(screen.getByRole('button', { name: '允许执行' })).toBeDisabled();
  });
  it('"记住该规则"默认不勾；勾选后允许回调 remember=true', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    const box = screen.getByRole('checkbox', { name: /记住该规则/ });
    expect(box).not.toBeChecked();
    await userEvent.click(box);
    await userEvent.click(screen.getByRole('button', { name: '允许执行' }));
    expect(onDecision).toHaveBeenCalledWith(true, true);
  });
  it('拒绝方向同样携带勾选态（后端忽略，形态透传）', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    await userEvent.click(screen.getByRole('checkbox', { name: /记住该规则/ }));
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false, true);
  });
});

describe('ApprovalCard ask_user 模式（goal P2 文本回答通道）', () => {
  const askApproval = {
    runId: 'r-1',
    callId: 'call-ask-1',
    tool: 'ask_user',
    preview: '{"question":"周三几点开会？"}',
  };
  it('ask 类卡片渲染多行回答输入与提交按钮，不渲染允许/拒绝/记住规则', () => {
    render(
      <ApprovalCard approval={askApproval} busy={false} onDecision={vi.fn()} onAnswer={vi.fn()} />,
    );
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '提交回答' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '允许执行' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '拒绝' })).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: /记住该规则/ })).not.toBeInTheDocument();
  });
  it('空白文本提交按钮禁用（后端停靠回填拒收空白串口径的前端对称拦截）', () => {
    render(
      <ApprovalCard approval={askApproval} busy={false} onDecision={vi.fn()} onAnswer={vi.fn()} />,
    );
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
  });
  it('提交以 trim 后文本回调 onAnswer，提交在途置灰防重入', async () => {
    const onAnswer = vi.fn(() => new Promise<void>(() => undefined));
    render(
      <ApprovalCard approval={askApproval} busy={false} onDecision={vi.fn()} onAnswer={onAnswer} />,
    );
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '  下午三点  ');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    expect(onAnswer).toHaveBeenCalledWith('下午三点');
    expect(screen.getByRole('button', { name: '提交回答' })).toBeDisabled();
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeDisabled();
  });
  it('提交失败回退可编辑态并提示（错误不吞——网络类错误与 4101 幂等收卡分流）', async () => {
    const onAnswer = vi.fn().mockRejectedValue(new Error('网络断开'));
    render(
      <ApprovalCard approval={askApproval} busy={false} onDecision={vi.fn()} onAnswer={onAnswer} />,
    );
    await userEvent.type(screen.getByRole('textbox', { name: '回答输入框' }), '下午三点');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => expect(screen.getByText('提交失败，请重试')).toBeInTheDocument());
    expect(screen.getByRole('button', { name: '提交回答' })).toBeEnabled();
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeEnabled();
  });
  it('非 ask 类（shell）不渲染回答输入（模式分流回归锚点）', () => {
    render(
      <ApprovalCard
        approval={{ runId: 'r-1', callId: 'call-1', tool: 'shell', preview: '危险命令' }}
        busy={false}
        onDecision={vi.fn()}
        onAnswer={vi.fn()}
      />,
    );
    expect(screen.queryByRole('textbox', { name: '回答输入框' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: '允许执行' })).toBeInTheDocument();
  });
});

describe('preview 友好化（流程测试用户反馈：原始 JSON 直显不可读）', () => {
  const askJson = {
    runId: 'r-1',
    callId: 'call-ask-1',
    tool: 'ask_user',
    preview: '{"question":"周三几点开会？"}',
  };
  it('ask 卡提取 question 文本展示（不直显原始 JSON）', () => {
    render(
      <ApprovalCard approval={askJson} busy={false} onDecision={vi.fn()} onAnswer={vi.fn()} />,
    );
    expect(screen.getByText('周三几点开会？')).toBeInTheDocument();
    expect(screen.queryByText('{"question":"周三几点开会？"}')).not.toBeInTheDocument();
  });
  it('ask 卡空 question 落兜底文案（模型未附带问题文本也可回答）', () => {
    render(
      <ApprovalCard
        approval={{ runId: 'r-1', callId: 'c', tool: 'ask_user', preview: '{"question":""}' }}
        busy={false}
        onDecision={vi.fn()}
        onAnswer={vi.fn()}
      />,
    );
    expect(screen.getByText(/模型未附带问题文本/)).toBeInTheDocument();
  });
  it('ask 卡 questions JSON 串数组形态取首项 question（真机 01a24dcf 行 13 形态）', () => {
    render(
      <ApprovalCard
        approval={{
          runId: 'r-1',
          callId: 'c',
          tool: 'ask_user',
          preview:
            '{"questions":"[{\\"question\\": \\"这次调研的重点方向是什么?\\", \\"header\\": \\"调研方向\\"}]"}',
        }}
        busy={false}
        onDecision={vi.fn()}
        onAnswer={vi.fn()}
      />,
    );
    expect(screen.getByText('这次调研的重点方向是什么?')).toBeInTheDocument();
  });
  it('shell 卡命令原文展示（$ 前缀等宽段）', () => {
    render(
      <ApprovalCard
        approval={{ runId: 'r-1', callId: 'c', tool: 'shell', preview: '{"command":"cd"}' }}
        busy={false}
        onDecision={vi.fn()}
      />,
    );
    expect(screen.getByRole('alert')).toHaveTextContent('cd');
  });
  it('非 JSON 原样透传（plain text preview 兼容）', () => {
    render(
      <ApprovalCard
        approval={{ runId: 'r-1', callId: 'c', tool: 'shell', preview: '危险命令' }}
        busy={false}
        onDecision={vi.fn()}
      />,
    );
    expect(screen.getByText('危险命令')).toBeInTheDocument();
  });
});
