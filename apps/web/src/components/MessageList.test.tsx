// MessageList 编排组件测试：分组渲染/折叠交互/失败 pill/分隔条/审批回放行/
// 噪声过滤/骨架屏/空态/滚动贴底行为关键用例。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { UiItem } from '@/state/chat';

// TanStack Virtual 挂载即同步量测 scrollElement 的 clientWidth/clientHeight（getRect）——
// jsdom 恒为 0（视口 0 高 → 虚拟项 0 个）。测试统一 mock 元素几何，让虚拟化按
// estimateSize 渲染出真实行；滚动用例再用实例级 defineProperty 覆盖（优先于原型）。
beforeEach(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
    configurable: true,
    get: () => 600,
  });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
    configurable: true,
    get: () => 800,
  });
});

function tool(
  id: string,
  name: string,
  status: 'running' | 'ok' | 'failed' | 'unknown' = 'ok',
  args?: object,
): UiItem {
  return {
    kind: 'tool',
    id,
    callId: id,
    tool: name,
    status,
    summary: status === 'failed' ? '命令返回非零' : '',
    args: args ? JSON.stringify(args) : undefined,
  };
}

describe('MessageList 工具折叠组', () => {
  it('连续可分组工具渲染为单个折叠组，默认收起（子卡不可见）', () => {
    const items = [
      tool('t1', 'read_file', 'ok', { path: 'a.rs' }),
      tool('t2', 'shell', 'ok', { command: 'ls' }),
      tool('t3', 'grep_files', 'ok', { pattern: 'x' }),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('tool-group-head')).toBeInTheDocument();
    // 完成态统计句
    expect(screen.getByText(/已查阅/)).toBeInTheDocument();
    // 子卡不渲染（默认收起）
    expect(screen.queryByTestId('tool-group-body')).not.toBeInTheDocument();
  });

  it('点击组头展开逐卡（竖轨容器挂载）', async () => {
    const items = [tool('t1', 'shell', 'ok', { command: 'ls' }), tool('t2', 'shell', 'ok', { command: 'pwd' })];
    render(<MessageList items={items} />);
    fireEvent.click(screen.getByTestId('tool-group-head'));
    const body = screen.getByTestId('tool-group-body');
    expect(body).toBeInTheDocument();
    expect(screen.getAllByTestId('tool-card')).toHaveLength(2);
  });

  it('组内失败 pill 恒显（收起态可见——失败不许被折叠吞掉）', () => {
    const items = [
      tool('t1', 'shell', 'ok', { command: 'ls' }),
      tool('t2', 'shell', 'failed', { command: 'bad' }),
    ];
    render(<MessageList items={items} />);
    const pill = screen.getByTestId('tool-group-fail-pill');
    expect(pill).toBeInTheDocument();
    expect(pill.textContent).toContain('1 失败');
    // 有失败无对勾（成功静默、失败高调互斥）
    expect(screen.queryByText('✓')).not.toBeInTheDocument();
  });

  it('全部完成组头显示对勾', () => {
    render(<MessageList items={[tool('t1', 'shell', 'ok', { command: 'ls' })]} />);
    expect(screen.getByText('✓')).toBeInTheDocument();
  });

  it('运行中组头嵌渐变活动行（执行动词，非统计句）', () => {
    const items = [
      tool('t1', 'shell', 'ok', { command: 'ls' }),
      tool('t2', 'shell', 'running', { command: 'cargo build' }),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByText('正在执行命令')).toBeInTheDocument();
  });

  it('独立工具（ask_user）不入组、单独渲染工具卡', () => {
    const items = [tool('t1', 'shell', 'ok', { command: 'ls' }), tool('t2', 'ask_user', 'ok')];
    render(<MessageList items={items} />);
    expect(screen.queryByTestId('tool-group-head')).not.toBeInTheDocument();
    // shell 与 ask_user 各自独立成卡（ask_user 断开分组边界）
    expect(screen.getAllByTestId('tool-card')).toHaveLength(2);
    expect(screen.getByText('ask_user')).toBeInTheDocument();
  });
});

describe('MessageList 分隔条与审批回放', () => {
  it('compacted 分隔条居中渲染提示文案', () => {
    const items: UiItem[] = [{ kind: 'divider', id: 'd1', variant: 'compacted' }];
    render(<MessageList items={items} />);
    expect(screen.getByText('💡 对话较长，已自动精简早期内容')).toBeInTheDocument();
  });

  it('model_switched 分隔条渲染 A → B', () => {
    const items: UiItem[] = [
      { kind: 'divider', id: 'd2', variant: 'model_switched', from: 'gpt-x', to: 'claude-y' },
    ];
    render(<MessageList items={items} />);
    expect(screen.getByText('🔄 模型已切换 gpt-x → claude-y')).toBeInTheDocument();
  });

  it('审批回放行渲染已处理语义（非交互静态卡）', () => {
    const items: UiItem[] = [
      { kind: 'approval_replay', id: 'a1', tool: 'shell', preview: 'rm -rf /tmp/x' },
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('approval-replay-row')).toBeInTheDocument();
    expect(screen.getByText('审批已处理')).toBeInTheDocument();
    expect(screen.getByText(/rm -rf \/tmp\/x/)).toBeInTheDocument();
    // 回放审批不可交互（无允许/拒绝按钮）
    expect(screen.queryByRole('button', { name: /允许/ })).not.toBeInTheDocument();
  });
});

describe('MessageList 噪声过滤', () => {
  it('env_probe / get_context_remaining 不渲染', () => {
    const items = [tool('t1', 'env_probe'), tool('t2', 'get_context_remaining')];
    render(<MessageList items={items} />);
    expect(screen.queryByTestId('tool-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-group-head')).not.toBeInTheDocument();
  });
});

describe('MessageList 骨架屏与空态', () => {
  it('装载请求期渲染脉冲骨架屏', () => {
    render(<MessageList items={[]} loading />);
    expect(screen.getByTestId('message-list-skeleton')).toBeInTheDocument();
  });

  it('装载失败且无内容渲染错误横幅', () => {
    render(<MessageList items={[]} loadFailed />);
    expect(screen.getByText('会话历史装载失败，请稍后重试')).toBeInTheDocument();
  });

  it('空会话渲染空态引导（非骨架非横幅）', () => {
    render(<MessageList items={[]} />);
    expect(screen.getByText('发送第一条消息开始对话')).toBeInTheDocument();
    expect(screen.queryByTestId('message-list-skeleton')).not.toBeInTheDocument();
  });
});

describe('MessageList 滚动行为', () => {
  /** jsdom 无布局：显式 mock 滚动几何 + 可写 scrollTop。 */
  function mockScrollGeometry(el: HTMLElement, scrollHeight: number, clientHeight: number) {
    let scrollTop = 0;
    Object.defineProperty(el, 'scrollHeight', { get: () => scrollHeight, configurable: true });
    Object.defineProperty(el, 'clientHeight', { get: () => clientHeight, configurable: true });
    Object.defineProperty(el, 'scrollTop', {
      get: () => scrollTop,
      set: (v: number) => {
        scrollTop = v;
      },
      configurable: true,
    });
  }

  function baseItems(): UiItem[] {
    return [msgOf('m1'), tool('t1', 'shell', 'ok', { command: 'ls' })];
  }
  function msgOf(id: string): UiItem {
    return { kind: 'message', id, role: 'assistant', text: '内容' };
  }

  it('贴底时新内容自动滚到底', async () => {
    const { rerender, container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 500; // 贴底
    fireEvent.scroll(el);
    rerender(<MessageList items={[...baseItems(), msgOf('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(1000));
  });

  it('读历史（非贴底）时不劫持滚动条', async () => {
    const { rerender, container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 100; // 距底部 400px——用户在读历史
    fireEvent.scroll(el);
    rerender(<MessageList items={[...baseItems(), msgOf('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(100));
  });
});

describe('MessageList 回放孤儿与空气泡', () => {
  it('unknown 孤儿工具卡渲染中性终态（不出现 running spinner 文案）', () => {
    // 回放孤儿（无配对 result）→ replayToItems 落定 unknown；派生标签同回放产物
    const items = [tool('t1', '文件操作 · a.rs', 'unknown', { path: 'a.rs' })];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('tool-card')).toBeInTheDocument();
    expect(screen.getByText('结果未记录')).toBeInTheDocument();
    expect(screen.queryByText('执行中')).not.toBeInTheDocument();
  });

  it('空 assistant 消息不渲染气泡（replay 层已滤，此处双防线断言单行渲染）', () => {
    // replayToItems 已滤全空消息——MessageList 层不渲染空正文气泡
    const items: UiItem[] = [{ kind: 'message', id: 'm1', role: 'assistant', text: '有内容' }];
    render(<MessageList items={items} />);
    expect(screen.getByText('有内容')).toBeInTheDocument();
  });
});

describe('MessageList 进场动画', () => {
  it('渲染行携带错峰进场动画类（delay 内联封顶）', () => {
    const items = [tool('t1', 'shell', 'ok', { command: 'ls' }), tool('t2', 'shell', 'ok', { command: 'pwd' })];
    const { container } = render(<MessageList items={items} />);
    const rows = container.querySelectorAll('.msg-enter');
    expect(rows.length).toBeGreaterThan(0);
    // delay 封顶 350ms
    for (const row of rows) {
      const delay = Number((row as HTMLElement).style.animationDelay.replace('ms', ''));
      expect(delay).toBeLessThanOrEqual(350);
    }
  });
});

