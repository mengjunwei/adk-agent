// MessageBubble 渲染形态测试：空气泡守卫 / 流式思考旁注 / 完成 details 双形态 / 附件区。
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MessageBubble } from '@/components/MessageBubble';
import type { MessageAttachment, MessageItem } from '@/state/chat';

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

// ---- 用户气泡附件区（当轮实时） ----

const IMG: MessageAttachment = {
  id: 'u-1',
  name: '截图.png',
  mime: 'image/png',
  size: 2048,
  kind: 1,
  url: 'blob:mock-1',
};
const DOC: MessageAttachment = { id: 'u-2', name: '报告.pdf', mime: 'application/pdf', size: 1048576, kind: 2 };

describe('MessageBubble 用户气泡附件区', () => {
  it('无附件项不渲染附件区（历史回放/纯文本消息形态不变）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '你好' })} />);
    expect(screen.queryByTestId('message-attachments')).not.toBeInTheDocument();
  });

  it('图片附件渲染 120px 缩略图（点击放大打开 lightbox，再点关闭）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '看图', attachments: [IMG] })} />);
    const thumb = screen.getByRole('button', { name: '放大查看 截图.png' });
    expect(thumb.querySelector('img')).toHaveAttribute('src', 'blob:mock-1');
    expect(thumb.querySelector('img')).toHaveClass('h-[120px]');
    // 默认无 lightbox，点击后 portal 到 body
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
    fireEvent.click(thumb);
    const lightbox = screen.getByTestId('attachment-lightbox');
    expect(lightbox.querySelector('img')).toHaveAttribute('alt', '截图.png');
    fireEvent.click(lightbox);
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
  });

  it('文档附件渲染文件胶囊（文件名+大小），不出缩略图', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC] })} />);
    expect(screen.getByTestId('attachment-capsule').textContent).toContain('报告.pdf');
    expect(screen.getByTestId('attachment-capsule').textContent).toContain('1.0 MB');
    expect(screen.queryByRole('button', { name: '放大查看 报告.pdf' })).not.toBeInTheDocument();
  });

  it('混合附件：图片缩略图与文档胶囊同区并存', () => {
    render(
      <MessageBubble item={msg({ role: 'user', text: '材料', attachments: [IMG, DOC] })} />,
    );
    expect(screen.getByRole('button', { name: '放大查看 截图.png' })).toBeInTheDocument();
    expect(screen.getByTestId('attachment-capsule')).toBeInTheDocument();
  });
});
