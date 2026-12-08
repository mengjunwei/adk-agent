import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { resetToolGroupExpandMemo, ToolCallGroup } from '@/components/ToolCallGroup';
import type { UiToolLike } from '@/utils/toolDisplay';

function item(overrides: Partial<UiToolLike>): UiToolLike {
  return {
    kind: 'tool',
    id: 't1',
    tool: 'shell',
    status: 'ok',
    summary: '',
    ...overrides,
  };
}

// jsdom 无布局：溢出检测靠覆盖 Element.prototype 尺寸 getter 模拟（scrollHeight > clientHeight）
// 原始 descriptor 只在首次覆盖时保存（重复覆盖不丢真实原型），afterEach 统一还原防污染
let savedSizes: {
  sh?: PropertyDescriptor;
  ch?: PropertyDescriptor;
} | null = null;
function mockOverflow(on: boolean) {
  const el = Element.prototype;
  if (!savedSizes) {
    savedSizes = {
      sh: Object.getOwnPropertyDescriptor(el, 'scrollHeight'),
      ch: Object.getOwnPropertyDescriptor(el, 'clientHeight'),
    };
  }
  Object.defineProperty(el, 'scrollHeight', { value: on ? 1000 : 0, configurable: true });
  Object.defineProperty(el, 'clientHeight', { value: on ? 500 : 0, configurable: true });
}
afterEach(() => {
  if (savedSizes) {
    if (savedSizes.sh) Object.defineProperty(Element.prototype, 'scrollHeight', savedSizes.sh);
    if (savedSizes.ch) Object.defineProperty(Element.prototype, 'clientHeight', savedSizes.ch);
    savedSizes = null;
  }
  vi.restoreAllMocks();
  // 模块级展开态记忆跨用例清空防污染（同组键复用——残留会让"点击展开"断言翻车）
  resetToolGroupExpandMemo();
});

describe('ToolCallGroup 组体增强', () => {
  it('展开后子卡隐藏状态标记与工具图标（组头对勾/失败 pill 已承载——✓ 仅组头 1 处）', async () => {
    const user = userEvent.setup();
    render(
      <ToolCallGroup
        items={[
          item({ id: 'a', tool: 'shell', status: 'ok', args: '{"command":"ls"}' }),
          item({ id: 'b', tool: 'read_file', status: 'ok', args: '{"path":"a.rs"}' }),
        ]}
      />,
    );
    await user.click(screen.getByTestId('tool-group-head'));
    // 组内子卡：无工具图标、无子卡级 ✓（全 ok 组：组头对勾恰 1 处）
    expect(screen.queryAllByTestId('tool-icon')).toHaveLength(0);
    const checks = screen.getAllByText('✓');
    expect(checks).toHaveLength(1);
    // 组内子卡展开体保留（点子卡主行可看命令）
    await user.click(screen.getAllByTestId('tool-card-head')[0] as Element);
    expect(screen.getByTestId('tool-card-cmd')).toHaveTextContent('ls');
  });

  it('内容不溢出：组体无 scroll-mask 渐隐类（jsdom scrollHeight 恒 0）', async () => {
    const user = userEvent.setup();
    render(<ToolCallGroup items={[item({ id: 'a' })]} />);
    await user.click(screen.getByTestId('tool-group-head'));
    // rAF 帧回调测量落定后再断言（恒不溢出 → 恒无渐隐类）
    await waitFor(() =>
      expect(screen.getByTestId('tool-group-body')).not.toHaveClass('tool-scroll-mask'),
    );
  });

  it('内容真溢出：JS 检测驱动加 scroll-mask 类；溢出解除后移除', async () => {
    mockOverflow(true);
    const user = userEvent.setup();
    render(
      <ToolCallGroup
        items={[
          item({ id: 'a' }),
          item({ id: 'b' }),
          item({ id: 'c' }),
        ]}
      />,
    );
    await user.click(screen.getByTestId('tool-group-head'));
    // rAF 帧回调测量后加类
    await waitFor(() =>
      expect(screen.getByTestId('tool-group-body')).toHaveClass('tool-scroll-mask'),
    );
    // 溢出解除（真实高度恢复）后类移除（重开触发重测）
    mockOverflow(false);
    await user.click(screen.getByTestId('tool-group-head'));
    await user.click(screen.getByTestId('tool-group-head'));
    await waitFor(() =>
      expect(screen.getByTestId('tool-group-body')).not.toHaveClass('tool-scroll-mask'),
    );
  });
});

describe('ToolCallGroup 展开态记忆（P1 审计 #3：虚拟化卸载重挂不归零）', () => {
  const GROUP = [
    { kind: 'tool', id: 'ga', tool: 'shell', status: 'ok', summary: '', args: '{"command":"ls"}' },
    { kind: 'tool', id: 'gb', tool: 'read_file', status: 'ok', summary: '', args: '{"path":"a.rs"}' },
  ] as UiToolLike[];

  it('展开→卸载→重挂：组展开态保持（组键=组首项 id 跨实例存活）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCallGroup items={GROUP} />);
    await user.click(screen.getByTestId('tool-group-head'));
    expect(screen.getByTestId('tool-group-body')).toBeInTheDocument();
    first.unmount();
    // 模拟虚拟化滚回重挂：全新组件实例、同组键——useState 归零被记忆兜住
    render(<ToolCallGroup items={GROUP} />);
    expect(screen.getByTestId('tool-group-body')).toBeInTheDocument();
    expect(screen.getByTestId('tool-group-head')).toHaveAttribute('aria-expanded', 'true');
  });

  it('收起写回：展开→收起→重挂保持收起（toggle 双向同步 Set）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCallGroup items={GROUP} />);
    await user.click(screen.getByTestId('tool-group-head'));
    await user.click(screen.getByTestId('tool-group-head'));
    first.unmount();
    render(<ToolCallGroup items={GROUP} />);
    expect(screen.queryByTestId('tool-group-body')).not.toBeInTheDocument();
  });

  it('resetToolGroupExpandMemo 清空记忆：重挂回落默认收起（会话切换收口）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCallGroup items={GROUP} />);
    await user.click(screen.getByTestId('tool-group-head'));
    first.unmount();
    resetToolGroupExpandMemo();
    render(<ToolCallGroup items={GROUP} />);
    expect(screen.queryByTestId('tool-group-body')).not.toBeInTheDocument();
  });
});
