import { fireEvent, render, screen, waitFor } from '@testing-library/react';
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
  it('展开后子卡隐藏前导图标（组头图标已承载）；全 ok 组无对勾无失败徽标', async () => {
    const user = userEvent.setup();
    render(
      <ToolCallGroup
        items={[
          item({ id: 'a', tool: 'shell', status: 'ok', args: '{"command":"ls"}' }),
          item({ id: 'b', tool: 'read_file', status: 'ok', args: '{"path":"a.rs"}' }),
        ]}
      />,
    );
    // 组头：代表图标 + 统计句（参照 l2e 摘要组头形态）
    const head = screen.getByTestId('tool-group-head');
    expect(head.querySelector('[data-testid="tool-icon"]')).not.toBeNull();
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('已查阅 1 项，已执行 1 命令');
    await user.click(head);
    // 组内子卡：无工具图标；参照实现成功静默——全文档无 ✓
    const body = screen.getByTestId('tool-group-body');
    expect(body.querySelectorAll('[data-testid="tool-icon"]')).toHaveLength(0);
    expect(screen.queryByText('✓')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-group-fail-pill')).not.toBeInTheDocument();
    // 展开体：左侧竖线缩进列表（before:border-l）
    expect(body.getAttribute('class')).toContain('before:border-l');
    // 组内子卡展开体保留（点子卡主行可看命令）
    await user.click(screen.getAllByTestId('tool-card-head')[0] as Element);
    expect(screen.getByTestId('tool-card-cmd')).toHaveTextContent('ls');
  });

  it('运行中组（非尾部运行组）组头：图标 + 进行态统计句（参照 l2e 常态分支）', () => {
    render(
      <ToolCallGroup
        items={[
          item({ id: 'a', tool: 'shell', status: 'ok', args: '{"command":"ls"}' }),
          item({ id: 'b', tool: 'shell', status: 'running', args: '{"command":"cargo build"}' }),
        ]}
      />,
    );
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('执行 2 命令');
    // 非尾部运行组不镜像活动行
    expect(screen.queryByTestId('tool-group-mirror')).not.toBeInTheDocument();
    expect(screen.getByTestId('tool-group').getAttribute('data-group-running')).toBe('true');
  });

  it('运行中无活动项（间隙态）：展开后统计句自身渐变（参照 m && !hasActiveItem）', () => {
    render(
      <ToolCallGroup
        live
        items={[
          item({ id: 'a', tool: 'shell', status: 'ok', args: '{"command":"ls"}' }),
          item({ id: 'b', tool: 'shell', status: 'ok', args: '{"command":"pwd"}' }),
        ]}
      />,
    );
    // 尾部运行组收起态仍镜像末行；展开后组头统计句渐变
    const mirror = screen.getByTestId('tool-group-mirror');
    expect(mirror).toHaveTextContent('已执行');
    expect(mirror).toHaveTextContent('pwd');
    fireEvent.click(screen.getByTestId('tool-group-head'));
    expect(screen.getByTestId('tool-group-stats').className).toContain('gradient-text');
  });

  it('尾部运行组（live）收起态：组头镜像当前活动行的完整摘要（参照 l2e 的 ST(summary)）', () => {
    render(
      <ToolCallGroup
        live
        items={[
          item({ id: 'a', tool: 'shell', status: 'ok', args: '{"command":"ls"}' }),
          item({ id: 'b', tool: 'read_file', status: 'running', args: '{"path":"a.rs"}' }),
        ]}
      />,
    );
    // 统计句让位活动行摘要
    expect(screen.queryByTestId('tool-group-stats')).not.toBeInTheDocument();
    const mirror = screen.getByTestId('tool-group-mirror');
    expect(mirror).toHaveTextContent('正在读取');
    expect(mirror).toHaveTextContent('a.rs');
    // 活动行动作标签渐变（运行态由文字承载）
    expect(mirror.querySelector('[data-testid="tool-kind-label"]')?.className).toContain(
      'gradient-text',
    );
    // 镜像态不可展开：无 chevron、无按钮语义（点击穿透到组头）
    expect(mirror.querySelector('[data-testid="tool-card-chevron"]')).toBeNull();
    expect(mirror.querySelector('[role="button"]')).toBeNull();
    // 点组头照常展开（镜像不拦截）
    fireEvent.click(screen.getByTestId('tool-group-head'));
    expect(screen.getByTestId('tool-group-body')).toBeInTheDocument();
    // 展开后组头恢复图标 + 统计句
    expect(screen.queryByTestId('tool-group-mirror')).not.toBeInTheDocument();
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('查阅 1 项，执行 1 命令');
  });

  it('尾部运行组活动项切换：内容键变化触发竖向滚动（RollingText——"轮播"推进感）', () => {
    const settled = item({ id: 'a', tool: 'read_file', status: 'ok', args: '{"path":"a.rs"}' });
    const { rerender } = render(
      <ToolCallGroup
        live
        items={[
          settled,
          item({ id: 'b', tool: 'read_file', status: 'running', args: '{"path":"b.rs"}' }),
        ]}
      />,
    );
    expect(screen.getByTestId('tool-group-mirror')).toHaveTextContent('b.rs');
    rerender(
      <ToolCallGroup
        live
        items={[
          settled,
          item({ id: 'b', tool: 'read_file', status: 'ok', args: '{"path":"b.rs"}' }),
          item({ id: 'c', tool: 'shell', status: 'running', args: '{"command":"cargo build"}' }),
        ]}
      />,
    );
    const roller = screen
      .getByTestId('tool-group-mirror')
      .querySelector('[data-testid="rolling-text"]');
    expect(roller?.getAttribute('data-rolling')).toBe('true');
    // 旧内容进退出位（向上浮出）、新内容入场（自下浮入）
    expect(roller?.querySelector('.roll-out')).toHaveTextContent('b.rs');
    expect(roller?.querySelector('.roll-in')).toHaveTextContent('cargo build');
  });

  it('尾部运行组的思考活动行：镜像「正在思考 <尾行>」（参照 AOn/Jhn）', () => {
    render(
      <ToolCallGroup
        live
        items={[
          item({ id: 'a', tool: 'read_file', status: 'ok', args: '{"path":"a.rs"}' }),
          { kind: 'reasoning', id: 'r1', text: '先看看目录\n再看端口', streaming: true },
        ]}
      />,
    );
    const mirror = screen.getByTestId('tool-group-mirror');
    expect(mirror).toHaveTextContent('正在思考');
    expect(mirror).toHaveTextContent('再看端口');
    // 思考活动行不出时长文案
    expect(mirror.querySelector('[data-testid="reasoning-duration"]')).toBeNull();
  });

  it('纯思考组：组头图标回落大脑、统计句「思考」（参照 Khn 的兜底文案）', async () => {
    const user = userEvent.setup();
    render(
      <ToolCallGroup
        items={[
          { kind: 'reasoning', id: 'r1', text: '先想', durationMs: 1200 },
          { kind: 'reasoning', id: 'r2', text: '再想', durationMs: 2400 },
        ]}
      />,
    );
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('思考');
    expect(
      screen.getByTestId('tool-group-icon').querySelector('[data-testid="tool-icon"]'),
    ).toBeNull();
    await user.click(screen.getByTestId('tool-group-head'));
    // 展开体：两条思考行各带时长
    expect(screen.getAllByTestId('reasoning-row')).toHaveLength(2);
    expect(screen.getAllByTestId('reasoning-duration')[0]).toHaveTextContent('持续了 2 秒');
    expect(screen.getAllByTestId('reasoning-duration')[1]).toHaveTextContent('持续了 3 秒');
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
    render(<ToolCallGroup items={[item({ id: 'a' }), item({ id: 'b' }), item({ id: 'c' })]} />);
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
    {
      kind: 'tool',
      id: 'gb',
      tool: 'read_file',
      status: 'ok',
      summary: '',
      args: '{"path":"a.rs"}',
    },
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
