// MessageBubble 渲染形态测试：空气泡守卫 / 流式思考旁注 / 完成 details 双形态。
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MessageBubble } from '@/components/MessageBubble';
import type { MessageItem } from '@/state/chat';

function msg(overrides: Partial<MessageItem>): MessageItem {
  return { kind: 'message', id: 'm1', role: 'assistant', text: '', ...overrides };
}

describe('MessageBubble 空气泡守卫', () => {
  it('text/thinking 全空且非流式不渲染任何容器', () => {
    const { container } = render(<MessageBubble item={msg({})} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('text 空但 thinking 有值仍渲染（details 卡承载）', () => {
    render(<MessageBubble item={msg({ thinking: '独白' })} />);
    expect(screen.getByText('思考过程')).toBeInTheDocument();
  });
});

describe('MessageBubble 思考旁注双形态（cortex 语义）', () => {
  it('纯思考流式期：独立轻量旁注行（正在思考渐变 + 默认收起），无气泡壳', () => {
    const { container } = render(
      <MessageBubble item={msg({ thinking: '推理中文本', streaming: true })} />,
    );
    expect(screen.getByText('正在思考')).toBeInTheDocument();
    // 默认收起：思考正文不可见
    expect(screen.queryByText('推理中文本')).not.toBeInTheDocument();
    // 不套气泡壳（空气泡修复：旧版此形态渲染完整空框）
    expect(container.querySelector('.rounded-2xl.border')).not.toBeInTheDocument();
  });

  it('流式期有 thinking 有 text：旁注 + 正文同屏（旁注在正文上方）', () => {
    render(
      <MessageBubble item={msg({ thinking: '推理', text: '正文答案', streaming: true })} />,
    );
    expect(screen.getByText('正在思考')).toBeInTheDocument();
    expect(screen.getByText('正文答案')).toBeInTheDocument();
  });

  it('完成态 thinking 走 details（现状保留），流式旁注不存活', () => {
    render(<MessageBubble item={msg({ thinking: '推理', text: '答案' })} />);
    expect(screen.getByText('思考过程')).toBeInTheDocument();
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument();
    expect(screen.getByText('答案')).toBeInTheDocument();
  });
});
