import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApprovalCard } from '@/components/ApprovalCard';

describe('ApprovalCard', () => {
  const approval = { runId: 'r-1', callId: 'call-1', tool: 'shell', preview: 'rm -rf build 需确认' };
  it('展示工具与预览，点击允许回调 true', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    expect(screen.getByText(/rm -rf build 需确认/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '允许' }));
    expect(onDecision).toHaveBeenCalledWith(true);
  });
  it('点击拒绝回调 false 且决策后按钮禁用', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false);
    expect(screen.getByRole('button', { name: '允许' })).toBeDisabled();
  });
});
