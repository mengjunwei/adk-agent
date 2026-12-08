// MessageBubble 渲染形态测试：空气泡守卫 / 流式思考旁注 / 完成 details 双形态 / 附件区 /
// 子代理通知行左侧卡分流（绝不冒充用户气泡）。
import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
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

  it('text 空但 thinking 有值且非流式：不渲染（历史思考卡撤除——参照实现"思考只在流式期存活"）', () => {
    const { container } = render(<MessageBubble item={msg({ thinking: '独白' })} />);
    // 思考数据保留在 item 上但完成后即消失（多轮循环重复标签噪声终结——用户实测差评）
    expect(container).toBeEmptyDOMElement();
  });
});

describe('MessageBubble hover 复制钮（Z4 对齐参照实现）', () => {
  it('助手完成态气泡挂复制钮：点击写剪贴板正文并打勾反馈，1.2s 后复位', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    vi.useFakeTimers();
    render(<MessageBubble item={msg({ text: '正文答案' })} />);
    const btn = screen.getByTestId('msg-copy-btn');
    expect(btn).toBeInTheDocument();
    // hover 显形锚：opacity-0 起始 + group-hover 显形（jsdom 不跑 CSS，断言类名）
    expect(btn.className).toContain('opacity-0');
    expect(btn.className).toContain('group-hover:opacity-100');
    fireEvent.click(btn);
    // act flush 微任务：writeText resolve → setCopied(true) → re-render
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('正文答案');
    expect(btn).toHaveAttribute('data-copied', 'true');
    expect(screen.getByText('✓')).toBeInTheDocument();
    // 1.2s 后打勾复位
    act(() => {
      vi.advanceTimersByTime(1300);
    });
    expect(btn).not.toHaveAttribute('data-copied');
    vi.useRealTimers();
  });

  it('流式在途不挂复制钮（正文未定不提供半截复制）', () => {
    render(<MessageBubble item={msg({ text: '正在回', streaming: true })} />);
    expect(screen.queryByTestId('msg-copy-btn')).not.toBeInTheDocument();
  });

  it('用户气泡挂复制钮：复制用户原文', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<MessageBubble item={msg({ role: 'user', text: '帮我修这个 bug' })} />);
    fireEvent.click(screen.getByTestId('msg-copy-btn'));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('帮我修这个 bug');
  });
});

describe('MessageBubble 思考旁注双形态', () => {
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

  it('流式期有 thinking 有 text：正文气泡不挂旁注（正文在出即思考已结束——真机 01a2535a 双卡走秒修复）', () => {
    render(
      <MessageBubble item={msg({ thinking: '推理', text: '正文答案', streaming: true })} />,
    );
    // 正文已出不再显示「正在思考」走秒标签（正文+标签同卡呈假活动，用户实测差评）
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument();
    expect(screen.getByText('正文答案')).toBeInTheDocument();
  });

  it('完成态不渲染思考折叠行（历史思考卡全面撤除），正文照常', () => {
    render(<MessageBubble item={msg({ thinking: '推理', text: '答案' })} />);
    expect(screen.queryByText('思考过程')).not.toBeInTheDocument();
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
const DOC_URL: MessageAttachment = { ...DOC, id: 'u-3', url: 'blob:mock-doc' };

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

  it('图片缩略图 hover 微放大（审计 P3 #23 对齐参考实现 scale(1.03)）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '看图', attachments: [IMG] })} />);
    const img = screen.getByRole('button', { name: '放大查看 截图.png' }).querySelector('img');
    expect(img?.className).toContain('hover:scale-[1.03]');
    expect(img?.className).toContain('transition-transform');
  });

  it('文档胶囊当轮有 url：包 <a download> 可取回原文件（审计 P3 #23）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC_URL] })} />);
    const capsule = screen.getByTestId('attachment-capsule');
    expect(capsule.tagName).toBe('A');
    expect(capsule).toHaveAttribute('href', 'blob:mock-doc');
    expect(capsule).toHaveAttribute('download', '报告.pdf');
  });

  it('文档胶囊无 url（回放路径）：维持纯展示 span 不可点（登记限制）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC] })} />);
    const capsule = screen.getByTestId('attachment-capsule');
    expect(capsule.tagName).toBe('SPAN');
    expect(capsule.textContent).toContain('报告.pdf');
  });
});

// ---- 子代理通知行：左侧状态卡 ----

const NOTICE_COMPLETED =
  '[sub-agent agent-market (01a250e0-0e98-772e-9beb-57de1b16e038) completed · run 8150e2e0-b938-444f-98d8-d2ae82472ada]\n报告全文第一行\nreport: ok';
const NOTICE_STARTED =
  '[sub-agent agent-tech (01a250e0-0e86-7004-b077-38d9061ab86b) started · run caba4995-9223-4807-abff-b194dea4f574] 后续内容...';
const NOTICE_FAILED =
  '[sub-agent agent-risk (01a250e0-0eab-72e1-a405-6b2558748dd6) failed · run 73f0776a-cc95-49ba-8c64-c34aef8b7cf4]\n预算耗尽';

describe('MessageBubble 子代理通知卡（不冒充用户气泡）', () => {
  it('user 消息匹配前缀：渲染左侧通知卡（名称/状态徽标/run 短码），无右侧用户气泡', () => {
    const { container } = render(
      <MessageBubble item={msg({ role: 'user', text: NOTICE_COMPLETED })} />,
    );
    expect(screen.getByTestId('subagent-notice')).toBeInTheDocument();
    expect(screen.getByText('子代理 agent-market')).toBeInTheDocument();
    expect(screen.getByTestId('subagent-notice-status').textContent).toBe('已完成');
    expect(screen.getByText('run 8150e2e0')).toBeInTheDocument();
    expect(screen.getByTestId('subagent-notice-body').textContent).toContain('报告全文第一行');
    // 左侧卡：绝不进用户气泡（无 justify-end 右侧容器 / 无 md-user 排版流）
    expect(container.querySelector('.justify-end')).not.toBeInTheDocument();
    expect(container.querySelector('.md-user')).not.toBeInTheDocument();
  });

  it('状态徽标三态色彩区分：started=运行中 / failed=失败 / completed=已完成', () => {
    const { rerender } = render(
      <MessageBubble item={msg({ role: 'user', text: NOTICE_STARTED })} />,
    );
    expect(screen.getByTestId('subagent-notice-status').textContent).toBe('运行中');
    expect(screen.getByTestId('subagent-notice-status')).toHaveClass('bg-[var(--doing)]');
    rerender(<MessageBubble item={msg({ role: 'user', text: NOTICE_FAILED })} />);
    expect(screen.getByTestId('subagent-notice-status').textContent).toBe('失败');
    expect(screen.getByTestId('subagent-notice-status')).toHaveClass('bg-[var(--error)]');
    rerender(<MessageBubble item={msg({ role: 'user', text: NOTICE_COMPLETED })} />);
    expect(screen.getByTestId('subagent-notice-status')).toHaveClass('bg-[var(--done)]');
  });

  it('长报告默认折叠，展开看全文再点收起（ChildAgentCard 正文折叠思想）', () => {
    const longBody = '详'.repeat(800);
    render(
      <MessageBubble
        item={{
          ...msg({ role: 'user' }),
          text: `[sub-agent agent-x (id-1) completed · run r-1]\n${longBody}`,
        }}
      />,
    );
    const body = screen.getByTestId('subagent-notice-body');
    expect(body.textContent).not.toContain(longBody); // 默认截断
    fireEvent.click(screen.getByTestId('subagent-notice-toggle'));
    expect(body.textContent).toContain(longBody); // 展开全文
    fireEvent.click(screen.getByTestId('subagent-notice-toggle'));
    expect(body.textContent).not.toContain(longBody); // 收起
  });

  it('普通用户消息不误判：仍渲染右侧用户气泡', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '你好，帮我调研一下' })} />);
    expect(screen.queryByTestId('subagent-notice')).not.toBeInTheDocument();
    expect(document.querySelector('.justify-end')).toBeInTheDocument();
    expect(document.querySelector('.md-user')).toBeInTheDocument();
  });

  it('assistant 消息携带同形前缀不识别（识别仅对 user 角色收口）', () => {
    render(<MessageBubble item={msg({ role: 'assistant', text: NOTICE_COMPLETED })} />);
    expect(screen.queryByTestId('subagent-notice')).not.toBeInTheDocument();
    expect(screen.getByText(/sub-agent agent-market/)).toBeInTheDocument();
  });
});

// ---- 留言板摘要信封剥离（终验 D-2：digest 以用户口吻气泡展示的修正） ----

describe('MessageBubble 留言板摘要信封（不冒充用户气泡）', () => {
  it('纯摘要行：中性系统旁注行（board-digest-note），无右侧用户气泡', () => {
    render(
      <MessageBubble
        item={msg({
          role: 'user',
          text: 'Message board: 1 channels, 0 unread notices. Use get_channels/list_threads to browse.',
        })}
      />,
    );
    expect(screen.getByTestId('board-digest-note')).toBeInTheDocument();
    expect(document.querySelector('.md-user')).not.toBeInTheDocument();
  });

  it('尾部拼接形态：摘要剥离为旁注行，用户原文照常渲染右侧气泡', () => {
    render(
      <MessageBubble
        item={msg({
          role: 'user',
          text: '帮我写调研报告Message board: 2 channels, 1 unread notices. Use get_channels/list_threads to browse.',
        })}
      />,
    );
    expect(screen.getByTestId('board-digest-note')).toBeInTheDocument();
    expect(document.querySelector('.md-user')?.textContent).toContain('帮我写调研报告');
    expect(document.querySelector('.md-user')?.textContent).not.toContain('Message board:');
  });
});
