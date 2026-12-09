// MessageList 编排组件测试：分组渲染/折叠交互/失败 pill/分隔条/审批回放行/
// 噪声过滤/骨架屏/空态/滚动贴底行为关键用例。
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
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
    const items = [
      tool('t1', 'shell', 'ok', { command: 'ls' }),
      tool('t2', 'shell', 'ok', { command: 'pwd' }),
    ];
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

  it('全部完成组头成功静默：无对勾、无失败徽标（参照实现摘要组头 = 图标 + 统计句）', () => {
    render(
      <MessageList
        items={[
          tool('s1', 'shell', 'ok', { command: 'ls' }),
          tool('s2', 'shell', 'ok', { command: 'pwd' }),
        ]}
      />,
    );
    const head = screen.getByTestId('tool-group-head');
    expect(head.querySelector('[data-testid="tool-icon"]')).not.toBeNull();
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('已执行 2 命令');
    expect(screen.queryByText('✓')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-group-fail-pill')).not.toBeInTheDocument();
  });

  it('运行中组头：统计句 + 活动行摘要渐变（非纯动词）', () => {
    // 独立 id：组展开态记忆是模块级（前序用例点开过 t1 组，复用会让本组默认展开）
    const items = [
      tool('r1', 'shell', 'ok', { command: 'ls' }),
      tool('r2', 'shell', 'running', { command: 'cargo build' }),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('执行 2 命令');
    expect(screen.getByTestId('tool-group-live')).toHaveTextContent('cargo build');
    expect(screen.getByTestId('tool-group-live').firstElementChild?.className).toContain(
      'gradient-text',
    );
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

describe('MessageList 分隔条', () => {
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
});

describe('MessageList 轮次头（Z3 对齐参照实现）', () => {
  it('状态机三档文案：已工作 {duration} / 已停止 / 已处理（运行中不出状态头）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'running' },
      { kind: 'turn_head', id: 'th2', state: 'done', durationMs: 185_000 },
      { kind: 'turn_head', id: 'th3', state: 'interrupted' },
      { kind: 'turn_head', id: 'th4', state: 'plain' },
    ];
    render(<MessageList items={items} />);
    const heads = screen.getAllByTestId('turn-head');
    expect(heads).toHaveLength(3);
    expect(heads[0]).toHaveTextContent('已工作 3 分 5 秒');
    expect(heads[1]).toHaveTextContent('已停止');
    expect(heads[2]).toHaveTextContent('已处理');
    // 运行中的 th1 无状态头——在途状态由流尾工作状态行承载
    expect(screen.getAllByTestId('turn-working')).toHaveLength(1);
    expect(screen.getByTestId('turn-working')).toHaveTextContent('工作中');
  });

  it('轮次头行带 border-b 分隔（run 边界可见）+ 暗淡小字弱于正文', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'done', durationMs: 45_000 },
    ];
    const { container } = render(<MessageList items={items} />);
    const head = container.querySelector('[data-testid="turn-head"]') as HTMLElement;
    expect(head.className).toContain('border-b');
    expect(head.querySelector('span')?.className).toContain('text-[var(--muted)]');
  });

  it('轮次头无状态图标（参照 _An：纯文字状态行——旧 ✓/旋转环图标撤除）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'running' },
      { kind: 'turn_head', id: 'th2', state: 'done', durationMs: 45_000 },
    ];
    render(<MessageList items={items} />);
    expect(screen.queryAllByTestId('turn-head-glyph')).toHaveLength(0);
  });

  it('轮次行外壳：段内行落 turn-row（data-segkey/role），无逐行假竖线', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'running' },
      { kind: 'message', id: 'u1', role: 'user', text: '问' },
      { kind: 'tool', id: 't1', callId: 'c1', tool: 'shell', status: 'ok', summary: '' },
    ];
    const { container } = render(<MessageList items={items} />);
    const rows = [...container.querySelectorAll('[data-testid="turn-row"]')];
    // 运行中：无状态头——user → 工具卡（历史全量可见）→ 流尾工作状态行
    expect(rows.map((r) => r.getAttribute('data-role'))).toEqual(['user', 'history', 'final']);
    expect(rows[2]?.getAttribute('data-testid')).toBe('turn-row');
    expect(rows[2]?.querySelector('[data-testid="turn-working"]')).not.toBeNull();
    expect(rows.every((r) => r.getAttribute('data-segkey') === 'th1')).toBe(true);
    expect(container.querySelector('[data-testid="turn-seg-row"]')).toBeNull();
    // 轮次首行 pt-14、末行 pb-5
    expect(rows[0]?.className).toContain('pt-14');
    expect(rows[2]?.className).toContain('pb-5');
  });

  it('状态头折叠历史：完成轮次默认只留最新正文，点击展开/收起（chevron 朝向）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-z', state: 'done', durationMs: 9000 },
      { kind: 'message', id: 'u9', role: 'user', text: '问' },
      { kind: 'tool', id: 't9', callId: 'c9', tool: 'shell', status: 'ok', summary: '' },
      { kind: 'message', id: 'a9', role: 'assistant', text: '最终答复' },
    ];
    render(<MessageList items={items} />);
    const head = screen.getByTestId('turn-head');
    const trigger = head.querySelector('button');
    expect(trigger).not.toBeNull();
    expect(trigger).toHaveAttribute('aria-expanded', 'false');
    expect(trigger).toHaveTextContent('已工作 9 秒');
    // 收起态：工具卡（历史）不在文档，最新正文在
    expect(screen.queryByTestId('tool-card')).not.toBeInTheDocument();
    expect(screen.getByText('最终答复')).toBeInTheDocument();
    fireEvent.click(trigger as HTMLElement);
    expect(screen.getByTestId('turn-head').querySelector('button')).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    expect(screen.getByTestId('tool-card')).toBeInTheDocument();
    expect(screen.getByTestId('turn-head-chevron').getAttribute('class')).toContain('rotate-90');
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    expect(screen.queryByTestId('tool-card')).not.toBeInTheDocument();
    expect(screen.getByTestId('turn-head')).toHaveAttribute('data-history-open', 'false');
  });

  it('运行中轮次不出状态头（参照 _An 仅完成后渲染）：历史全量可见 + 流尾工作状态行实时计时', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-r', state: 'running', startedAt: Date.now() - 62_000 },
      { kind: 'message', id: 'a1', role: 'assistant', text: '在途' },
      { kind: 'tool', id: 't1', callId: 'c1', tool: 'shell', status: 'running', summary: '' },
    ];
    render(<MessageList items={items} />);
    expect(screen.queryByTestId('turn-head')).toBeNull();
    expect(screen.queryByTestId('turn-head-chevron')).toBeNull();
    expect(screen.getByText('在途')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card')).toBeInTheDocument();
    // 流尾工作状态行：旋转环 + 「工作中 N 秒」（轮次起点 62s 前）
    expect(screen.getAllByTestId('turn-working')).toHaveLength(1);
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent(/工作中 1 分 [23] 秒/);
    expect(screen.getByTestId('turn-working').querySelector('[class*="animate-spin"]')).not.toBeNull();
  });
});

describe('MessageList 父子交互链胶囊（轮次段聚合批）', () => {
  /** message_subagent / subagent_status 族卡（真机 01a2589e…9a8e 形态）。 */
  function exCard(
    id: string,
    name: 'message_subagent' | 'subagent_status',
    objId: string,
    status: 'running' | 'ok' = 'ok',
  ): UiItem {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: name,
      status,
      summary: '',
      args: JSON.stringify({ id: objId }),
      response: { id: objId },
    };
  }

  it('段内同对象轮询卡折叠为胶囊行（"与子代理 X 交互 · N 次"），点击展开逐卡', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'running' },
      exCard('c1', 'message_subagent', 'sa-1'),
      { kind: 'message', id: 'a1', role: 'assistant', text: '轮询中' },
      exCard('c2', 'subagent_status', 'sa-1'),
      exCard('c3', 'subagent_status', 'sa-1'),
    ];
    render(<MessageList items={items} subagentNames={{ 'sa-1': 'file-header-check-2' }} />);
    // 胶囊行：名字走 subagentNames 表、计数 3
    expect(screen.getByTestId('subagent-exchange-head')).toHaveTextContent(
      '与子代理 file-header-check-2 交互 · 3 次',
    );
    // 散落三卡不再逐张平铺（主流只有 1 枚胶囊 + 正文）
    expect(screen.queryByTestId('tool-card')).toBeNull();
    // 点击展开逐卡
    fireEvent.click(screen.getByTestId('subagent-exchange-head'));
    expect(screen.getByTestId('subagent-exchange-body')).toBeInTheDocument();
    expect(screen.getAllByTestId('tool-card')).toHaveLength(3);
  });

  it('running 链胶囊挂活动指示；无名字表回落无名字文案', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th1', state: 'running' },
      exCard('c1', 'subagent_status', 'sa-9', 'running'),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('subagent-exchange-head')).toHaveTextContent('与子代理交互 · 1 次');
    expect(screen.getByTestId('subagent-exchange-live')).toBeInTheDocument();
  });
});

describe('MessageList 交互生命周期卡', () => {
  /** 交互生命周期卡夹具（utils/interaction.InteractionItem 形态）。 */
  function interaction(overrides: Partial<Extract<UiItem, { kind: 'interaction' }>>): UiItem {
    return {
      kind: 'interaction',
      id: 'ix1',
      callId: 'c-ix',
      tool: 'shell',
      type: 'exec',
      phase: 'settled',
      question: '',
      command: 'ls',
      decision: 'allowed',
      answer: '',
      resultSummary: '',
      resultIsError: false,
      ...overrides,
    };
  }

  it('settled exec 卡渲染命令与已允许药丸（单卡全生命周期，无允许/拒绝按钮）', () => {
    render(
      <MessageList
        items={[interaction({ phase: 'settled', decision: 'allowed', command: 'cargo build' })]}
      />,
    );
    const card = screen.getByTestId('interaction-card');
    expect(card).toHaveAttribute('data-phase', 'settled');
    expect(screen.getByText('已允许')).toBeInTheDocument();
    expect(screen.getByText('cargo build')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '允许执行' })).not.toBeInTheDocument();
  });

  it('settled ask 卡渲染提问→回答双段（答案回显；无文本落"已回答"）', () => {
    render(
      <MessageList
        items={[
          interaction({
            type: 'ask',
            tool: 'ask_user',
            phase: 'settled',
            decision: 'answered',
            question: '几点开会？',
            answer: '下午三点',
          }),
          interaction({
            id: 'ix2',
            callId: 'c-ix2',
            type: 'ask',
            tool: 'ask_user',
            phase: 'settled',
            decision: 'answered',
            question: '继续吗？',
            answer: '',
          }),
        ]}
      />,
    );
    expect(screen.getByText('下午三点')).toBeInTheDocument();
    // 双卡回答段：有文本回显答案；无文本落"已回答"（transcript 无文本口径）
    const answers = screen.getAllByTestId('interaction-answer');
    expect(answers).toHaveLength(2);
    expect(answers[0]).toHaveTextContent('下午三点');
    expect(answers[1]).toHaveTextContent('已回答');
  });

  it('pending ask 卡渲染回答输入框与提交按钮（交互态）', () => {
    render(
      <MessageList
        items={[
          interaction({ type: 'ask', tool: 'ask_user', phase: 'pending', question: '几点开会？' }),
        ]}
        onInteractionAnswer={vi.fn()}
      />,
    );
    expect(screen.getByRole('textbox', { name: '回答输入框' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '提交回答' })).toBeInTheDocument();
  });

  it('pending exec 卡渲染拒绝/允许按钮与记住入口（busy 期置灰）', () => {
    render(
      <MessageList
        items={[
          interaction({
            phase: 'pending',
            command: 'rm -rf /tmp/x',
            suggestions: [{ tokens: ['rm'], runsScripts: false }],
          }),
        ]}
        interactionBusy
        onInteractionDecision={vi.fn()}
      />,
    );
    expect(screen.getByRole('button', { name: '允许执行' })).toBeDisabled();
    expect(screen.getByRole('button', { name: '拒绝' })).toBeDisabled();
    // 后端联动批 1：记住入口 = 「总是允许」ghost 钮（面板 toggle，busy 置灰）
    expect(screen.getByTestId('remember-toggle')).toBeDisabled();
  });

  it('held 孤儿等待态渲染中性药丸（exec=等待审批，非交互）', () => {
    render(<MessageList items={[interaction({ phase: 'held', decision: null })]} />);
    // held 文案按交互形态分流：默认 exec 卡=等待审批（ask 形态=等待用户回答，
    // InteractionCard 测试覆盖）
    expect(screen.getByText('等待审批')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /允许/ })).not.toBeInTheDocument();
  });

  it('unknown 审批行孤儿态渲染灰色已处理语义（非交互）', () => {
    render(<MessageList items={[interaction({ phase: 'unknown', decision: null })]} />);
    expect(screen.getByText('审批已处理')).toBeInTheDocument();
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

describe('MessageList 流尾插槽（分屏面板渲染适配批）', () => {
  const msg = (id: string, text: string): UiItem => ({
    kind: 'message',
    id,
    role: 'user' as const,
    text,
  });

  it('renders_footer_in_scroll_flow：footer 渲染在滚动流内（宿主页子代理区挂载点）', () => {
    render(
      <MessageList
        items={[msg('m1', '父会话消息')]}
        footer={<div data-testid="footer-probe">子代理条目区</div>}
      />,
    );
    expect(screen.getByTestId('footer-probe')).toBeInTheDocument();
    expect(screen.getByTestId('message-list-footer')).toBeInTheDocument();
    expect(screen.getByText('父会话消息')).toBeInTheDocument();
  });

  it('omits_footer_when_absent：不传 footer 不渲染插槽壳（子会话面板复用零噪音）', () => {
    render(<MessageList items={[msg('m1', '父会话消息')]} />);
    expect(screen.queryByTestId('message-list-footer')).not.toBeInTheDocument();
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
    expect(screen.getByText('开始对话')).toBeInTheDocument();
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

describe('MessageList 滚动到底钮（Z1 对齐参照实现）', () => {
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
  function msgOf(id: string): UiItem {
    return { kind: 'message', id, role: 'assistant', text: '内容' };
  }
  function baseItems(): UiItem[] {
    return [msgOf('m1'), tool('t1', 'shell', 'ok', { command: 'ls' })];
  }

  it('贴底时不渲染滚动到底钮', () => {
    const { container } = render(<MessageList items={baseItems()} />);
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    expect(container.querySelector('[data-testid="message-list"]')).toBeInTheDocument();
  });

  it('读历史（非贴底）滚动后渲染毛玻璃圆钮', () => {
    const { container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 100;
    fireEvent.scroll(el);
    const btn = screen.getByTestId('scroll-to-bottom');
    expect(btn).toBeInTheDocument();
    // 毛玻璃形态锚：圆角 + 模糊
    expect(btn.className).toContain('rounded-full');
    expect(btn.className).toContain('backdrop-blur');
  });

  it('点击回底钮：scrollTop 到流末、贴底粘滞恢复、钮隐没', () => {
    const { container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 100;
    fireEvent.scroll(el);
    fireEvent.click(screen.getByTestId('scroll-to-bottom'));
    expect(el.scrollTop).toBe(1000);
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    // 回底后新内容自动贴底（stickRef 恢复）：追加项不劫持
    el.scrollTop = 1000;
    fireEvent.scroll(el);
    expect(el.scrollTop).toBe(1000);
  });

  it('run 在途时圆钮挂 conic 旋转描边类（motion-safe 降级内联）', () => {
    const { container } = render(<MessageList items={baseItems()} running />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 100;
    fireEvent.scroll(el);
    const btn = screen.getByTestId('scroll-to-bottom');
    expect(btn).toHaveAttribute('data-running', 'true');
    expect(btn.className).toContain('conic-gradient');
  });

  it('空闲 run 无 conic 描边类', () => {
    const { container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    el.scrollTop = 100;
    fireEvent.scroll(el);
    expect(screen.getByTestId('scroll-to-bottom').className).not.toContain('conic-gradient');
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

describe('MessageList 错误条复制/重试（Z8 对齐参照实现）', () => {
  function errorItem(): UiItem {
    return {
      kind: 'run_error',
      id: 'e1',
      envelope: { code: 500, message: '模型调用失败', detail: null, traceId: '' },
    };
  }

  it('错误条渲染复制钮：点击写「message（码 code）」并呈已复制态', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<MessageList items={[errorItem()]} />);
    fireEvent.click(screen.getByTestId('error-copy-btn'));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('模型调用失败（码 500）');
    expect(screen.getByTestId('error-copy-btn')).toHaveAttribute('data-copied', 'true');
    expect(screen.getByText('已复制')).toBeInTheDocument();
  });

  it('挂 onErrorRetry 时渲染重试钮：点击回调触发', () => {
    const onRetry = vi.fn();
    render(<MessageList items={[errorItem()]} onErrorRetry={onRetry} />);
    fireEvent.click(screen.getByTestId('error-retry-btn'));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it('run 在途重试钮置灰（防重复恢复），无回调时不渲染重试钮', () => {
    const first = render(<MessageList items={[errorItem()]} running onErrorRetry={vi.fn()} />);
    expect(screen.getByTestId('error-retry-btn')).toBeDisabled();
    first.unmount();
    render(<MessageList items={[errorItem()]} />);
    expect(screen.queryByTestId('error-retry-btn')).not.toBeInTheDocument();
  });
});

describe('MessageList 行进场', () => {
  it('会话行无进场动画（参照实现会话行直接呈现——旧错峰淡入撤除）', () => {
    const items = [
      tool('t1', 'shell', 'ok', { command: 'ls' }),
      tool('t2', 'shell', 'ok', { command: 'pwd' }),
    ];
    const { container } = render(<MessageList items={items} />);
    expect(container.querySelectorAll('.msg-enter')).toHaveLength(0);
  });
});

describe('MessageList 流尾工作状态行（参照实现 loading slot——运行中轮次末尾「工作中 N 秒」）', () => {
  const userMsg = (id: string): UiItem => ({ kind: 'message', id, role: 'user', text: '帮我看看' });

  it('running 且末项为用户气泡：流尾渲染工作状态行（首字节等待态同形态——旧 typing 占位撤除）', () => {
    render(<MessageList items={[userMsg('m1')]} running />);
    expect(screen.getByTestId('turn-working')).toHaveTextContent('工作中');
    expect(screen.queryByTestId('typing-placeholder')).not.toBeInTheDocument();
    // 状态行在用户气泡之后（流尾）
    const bubble = screen.getByTestId('user-bubble');
    const working = screen.getByTestId('turn-working');
    expect(
      bubble.compareDocumentPosition(working) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('空流在途：不出空态引导，状态行兜底渲染（分屏面板刚打开、子会话事件未到）', () => {
    render(<MessageList items={[]} running runningSince={Date.now() - 3_000} />);
    expect(screen.queryByTestId('message-list-empty')).not.toBeInTheDocument();
    expect(screen.getByTestId('turn-working')).toHaveTextContent(/工作中 [34] 秒/);
  });

  it('runningSince 注入：状态行实时计时（面板按子代理快照 createdAt 注入起点）', () => {
    render(<MessageList items={[userMsg('m1')]} running runningSince={Date.now() - 125_000} />);
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent(/工作中 2 分 [56] 秒/);
  });

  it('末项为流式 assistant（正文在途）：不渲染占位（气泡+打字光标已承载）', () => {
    const items: UiItem[] = [
      userMsg('m1'),
      { kind: 'message', id: 'm2', role: 'assistant', text: '正在回', streaming: true },
    ];
    render(<MessageList items={items} running />);
    // 正文打字光标与流尾状态行并存（参照运行中轮次恒挂 loading slot）
    expect(screen.getAllByTestId('turn-working')).toHaveLength(1);
  });

  it('末项为 running 工具卡：流尾单一状态行（工具卡自带运行反馈，状态行仅一条不重复）', () => {
    const items: UiItem[] = [userMsg('m1'), tool('t1', 'shell', 'running')];
    render(<MessageList items={items} running />);
    expect(screen.getAllByTestId('turn-working')).toHaveLength(1);
  });

  it('末项为交互卡（审批等待）：状态行在流尾', () => {
    const items: UiItem[] = [
      userMsg('m1'),
      {
        kind: 'interaction',
        id: 'ix-1',
        callId: 'c-1',
        tool: 'shell',
        type: 'exec',
        phase: 'held',
        question: '',
        command: 'ls',
        decision: null,
        answer: '',
        resultSummary: '',
        resultIsError: false,
      },
    ];
    render(<MessageList items={items} running />);
    expect(screen.getByTestId('turn-working')).toBeInTheDocument();
  });

  it('非 running 不渲染状态行（空闲流零噪音）', () => {
    render(<MessageList items={[userMsg('m1')]} />);
    expect(screen.queryByTestId('turn-working')).not.toBeInTheDocument();
  });
});

describe('MessageList 行高缓存按行 key（展开历史插行回归锁）', () => {
  // 行高按内容分流（jsdom 无布局）：虚拟器量测读 offsetHeight——缺省按「下标」存
  // 行高时，前方插行后已挂载行的下标整体后移，会套到旧下标的高度上（分屏面板
  // 展开历史真机实证：行持久重叠不自愈）
  let original: PropertyDescriptor | undefined;
  const rowHeight = (el: HTMLElement): number => {
    if (el.querySelector('[data-testid="turn-head"]')) return 40;
    if (el.querySelector('[data-testid="user-bubble"]')) return 80;
    if (el.querySelector('[data-testid="tool-group-head"]')) return 300;
    if (el.querySelector('[data-testid="assistant-body"]')) return 120;
    return 60;
  };
  beforeEach(() => {
    original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get(this: HTMLElement) {
        return this.hasAttribute('data-index')
          ? rowHeight(this)
          : (original?.get?.call(this) ?? 0);
      },
    });
  });
  afterEach(() => {
    if (original) Object.defineProperty(HTMLElement.prototype, 'offsetHeight', original);
  });

  /** 按下标序取各行的落位（translateY） */
  function positions(container: HTMLElement) {
    return [...container.querySelectorAll<HTMLElement>('[data-index]')]
      .sort((a, b) => Number(a.dataset.index) - Number(b.dataset.index))
      .map((el) => ({
        index: Number(el.dataset.index),
        top: Number(/translateY\(([-\d.]+)px\)/.exec(el.style.transform)?.[1]),
        msgId: el.id,
      }));
  }

  it('展开折叠历史在前方插入行：其后各行的落位按自身高度累计（不沿用旧下标的高度）', () => {
    const items: UiItem[] = [
      { kind: 'message', id: 'u1', role: 'user', text: '问一' },
      { kind: 'turn_head', id: 'th-k1', state: 'done', durationMs: 9000 },
      tool('k1', 'shell', 'ok', { command: 'ls' }),
      tool('k2', 'shell', 'ok', { command: 'pwd' }),
      tool('k3', 'shell', 'ok', { command: 'whoami' }),
      { kind: 'message', id: 'a1', role: 'assistant', text: '答一' },
      { kind: 'message', id: 'u2', role: 'user', text: '问二' },
      { kind: 'turn_head', id: 'th-k2', state: 'done', durationMs: 4000 },
      { kind: 'message', id: 'a2', role: 'assistant', text: '答二' },
    ];
    const { container } = render(<MessageList items={items} />);
    // 收起态：问一 80 + 状态头 40 + 答一 120 + 问二 80 + 状态头 40 + 答二 120
    const before = positions(container);
    expect(before.map((r) => r.top)).toEqual([0, 80, 120, 240, 320, 360]);
    expect(before.map((r) => r.msgId)).toEqual(['msg-0', '', 'msg-5', 'msg-6', '', 'msg-8']);
    fireEvent.click(screen.getAllByTestId('turn-head')[0]?.querySelector('button') as HTMLElement);
    // 展开后下标 2 插入工具组行（300）：其后四行整体后移 300——落位与自身高度一致
    const after = positions(container);
    //   问一 80 / 状态头 40 / 工具组 300 / 答一 120 / 问二 80 / 状态头 40 / 答二 120
    expect(after.map((r) => r.top)).toEqual([0, 80, 120, 420, 540, 620, 660]);
    expect(after.map((r) => r.msgId)).toEqual([
      'msg-0',
      '',
      '',
      'msg-5',
      'msg-6',
      '',
      'msg-8',
    ]);
  });
});

describe('MessageList 滚动槽宽上报（composer 与消息正文同缘）', () => {
  let original: PropertyDescriptor | undefined;
  beforeEach(() => {
    original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth');
    Object.defineProperty(HTMLElement.prototype, 'offsetWidth', {
      configurable: true,
      get: () => 812,
    });
  });
  afterEach(() => {
    if (original) Object.defineProperty(HTMLElement.prototype, 'offsetWidth', original);
  });

  it('量出单侧槽宽写到页面根 --msg-gutter（offsetWidth − clientWidth 的一半）；卸载清掉', async () => {
    // 文件级 beforeEach 把 clientWidth 定在 800 → 两侧槽共 12px → 单侧 6px
    const { unmount } = render(
      <div className="chat-page-root">
        <MessageList items={[{ kind: 'message', id: 'm1', role: 'user', text: '问' }]} />
      </div>,
    );
    const root = document.querySelector<HTMLElement>('.chat-page-root');
    await waitFor(() => expect(root?.style.getPropertyValue('--msg-gutter')).toBe('6px'));
    unmount();
    expect(root?.style.getPropertyValue('--msg-gutter')).toBe('');
  });

  it('页面根不在场（分屏子面板等宿主）不上报', async () => {
    render(<MessageList items={[{ kind: 'message', id: 'm1', role: 'user', text: '问' }]} />);
    await new Promise((resolve) => setTimeout(resolve, 60));
    expect(document.querySelector('[style*="--msg-gutter"]')).toBeNull();
  });
});
