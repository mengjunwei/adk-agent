// board 通知条最小 UI 测试（登记项 3）：摘要文案渲染 + 点击展开/收起 preview
// + × 关闭回调三要素。断言纪律与既有组件测试一致：中文文案、testid 寻址、
// 中文注释；零网络依赖（纯 props 驱动展示组件）。
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { BoardNoticeBar } from '@/components/BoardNoticeBar';
import type { BoardNotice } from '@/state/chat';

/** BoardNotice 夹具（字段口径与 chat.tsx reducer board_message_arrived 产出一致）。 */
function notice(overrides: Partial<BoardNotice>): BoardNotice {
  return {
    fromSession: 'aaaaaaaa-1234-5678',
    channel: 'plan',
    preview: '规划会话：已产出依赖整理草案（截断摘要）',
    arrivedAt: '2026-12-06T08:30:00.000Z',
    ...overrides,
  };
}

describe('BoardNoticeBar', () => {
  it('renders_summary_bar：默认收起——来源会话截短 8 位 + 频道可见，preview 不可见', () => {
    render(<BoardNoticeBar notice={notice({})} onDismiss={vi.fn()} />);
    expect(screen.getByTestId('board-notice-bar')).toBeInTheDocument();
    // 来源会话截短 8 位展示（与会话页头 sessionId.slice(0, 8) 惯例一致）
    expect(screen.getByTestId('board-notice-text')).toHaveTextContent(
      '收到来自会话 aaaaaaaa 的板消息（频道 plan',
    );
    // 默认收起：preview 不渲染（点击展开后才可见）
    expect(screen.queryByTestId('board-notice-preview')).toBeNull();
    expect(screen.getByRole('button', { name: /收到来自会话/ })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
  });

  it('click_toggles_preview：点击展开 preview，再点收起', async () => {
    render(<BoardNoticeBar notice={notice({})} onDismiss={vi.fn()} />);
    const toggle = screen.getByRole('button', { name: /收到来自会话/ });
    await userEvent.click(toggle);
    expect(screen.getByTestId('board-notice-preview')).toHaveTextContent(
      '规划会话：已产出依赖整理草案（截断摘要）',
    );
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    await userEvent.click(toggle);
    expect(screen.queryByTestId('board-notice-preview')).toBeNull();
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
  });

  it('dismiss_calls_callback：× 关闭按钮回调 onDismiss（board_notice_dismiss 消账）', async () => {
    const onDismiss = vi.fn();
    render(<BoardNoticeBar notice={notice({})} onDismiss={onDismiss} />);
    await userEvent.click(screen.getByRole('button', { name: '关闭板通知' }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
