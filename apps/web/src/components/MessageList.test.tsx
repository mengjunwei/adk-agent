// MessageList 编排组件测试：分组渲染/折叠交互/失败 pill/分隔条/审批回放行/
// 噪声过滤/骨架屏/空态/滚动贴底行为关键用例。
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { SubagentSnapshot } from '@/api/types';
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

  it('无轮次上下文的运行中组（lead 区）：进行态统计句，不镜像活动行', () => {
    // 独立 id：组展开态记忆是模块级（前序用例点开过 t1 组，复用会让本组默认展开）
    const items = [
      tool('r1', 'shell', 'ok', { command: 'ls' }),
      tool('r2', 'shell', 'running', { command: 'cargo build' }),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('tool-group-stats')).toHaveTextContent('执行 2 命令');
    expect(screen.queryByTestId('tool-group-mirror')).not.toBeInTheDocument();
  });

  it('运行中轮次的尾部组：组头镜像活动行完整摘要并随活动项切换滚动（参照 l2e 尾部运行组）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-live', state: 'running' },
      tool('r1', 'shell', 'ok', { command: 'ls' }),
      tool('r2', 'shell', 'running', { command: 'cargo build' }),
    ];
    const { rerender } = render(<MessageList items={items} />);
    const group = screen.getByTestId('tool-group');
    expect(group.getAttribute('data-group-live')).toBe('true');
    expect(screen.getByTestId('tool-group-mirror')).toHaveTextContent('cargo build');
    // 流式推进：活动项切换 → 竖向滚动
    rerender(
      <MessageList
        items={[
          items[0] as UiItem,
          tool('r1', 'shell', 'ok', { command: 'ls' }),
          tool('r2', 'shell', 'ok', { command: 'cargo build' }),
          tool('r3', 'read_file', 'running', { path: 'src/main.rs' }),
        ]}
      />,
    );
    const roller = screen
      .getByTestId('tool-group-mirror')
      .querySelector('[data-testid="rolling-text"]');
    expect(roller?.getAttribute('data-rolling')).toBe('true');
    expect(roller?.querySelector('.roll-out')).toHaveTextContent('cargo build');
    // 文件类摘要显示文件名
    expect(roller?.querySelector('.roll-in')).toHaveTextContent('main.rs');
    // 流尾工作状态行照常
    expect(screen.getByTestId('turn-working')).toBeInTheDocument();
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
    const items: UiItem[] = [{ kind: 'turn_head', id: 'th1', state: 'done', durationMs: 45_000 }];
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
    // 展开态整体块：状态头与历史同卡（turn-block），按钮/工具卡/箭头在块内
    const block = screen.getByTestId('turn-block');
    expect(block.querySelector('button')).toHaveAttribute('aria-expanded', 'true');
    expect(block.querySelector('[data-testid="tool-card"]')).not.toBeNull();
    expect(
      block.querySelector('[data-testid="turn-head-chevron"]')?.getAttribute('class'),
    ).toContain('rotate-90');
    fireEvent.click(block.querySelector('button') as HTMLElement);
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
    // 流尾工作状态行（用户裁定：不挂加载动画——纯文字标签 + 实时时长两段，
    // 时长等宽小字弱色；旋转球/渐变流动已撤除）
    expect(screen.getAllByTestId('turn-working')).toHaveLength(1);
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent('工作中');
    expect(screen.getByTestId('turn-working-elapsed')).toHaveTextContent(/1 分 [23] 秒/);
    expect(screen.getByTestId('turn-working').querySelector('svg')).toBeNull();
    expect(screen.getByTestId('turn-working').querySelector('[class*="animate-spin"]')).toBeNull();
    expect(screen.getByTestId('turn-working-label').className).not.toContain('gradient-text');
    expect(screen.getByTestId('turn-working-elapsed').className).toContain('font-mono');
  });
});

describe('MessageList 子智能体行（参照 Ggn agentToolCall）', () => {
  /** 启动行（回执带子代理实例 id——真机 01a2589e…9a8e ordinal 6/9 形态）。 */
  function launch(id: string, subId: string): UiItem {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: 'start_subagent',
      status: 'ok',
      summary: '',
      args: JSON.stringify({
        name: 'file-header-check-2',
        task: '查看报告开头几行\n1. 只读前 10 行\n2. 回报内容',
      }),
      response: { id: subId, name: 'file-header-check-2', status: 'queued' },
    };
  }
  /** 状态轮询卡（args.id 指向子代理实例）。 */
  function poll(id: string, subId: string, child: string = 'running'): UiItem {
    return {
      kind: 'tool',
      id,
      callId: `call-${id}`,
      tool: 'subagent_status',
      status: 'ok',
      summary: '',
      args: JSON.stringify({ id: subId }),
      response: { id: subId, name: 'file-header-check-2', status: child },
    };
  }
  function snapshot(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
    return {
      id: 'sa-1',
      name: 'file-header-check-2',
      agent: 'root',
      status: 'running',
      mode: 'fresh',
      sessionId: 'subagent-sa-1',
      parentSessionId: 'p',
      depth: 1,
      runs: 1,
      task: '查看报告开头几行',
      resultPreview: null,
      errorPreview: null,
      toolCount: null,
      currentTool: null,
      diffStats: null,
      notifyParent: true,
      createdAt: '2026-12-09T04:46:59.000Z',
      updatedAt: '2026-12-09T04:47:00.000Z',
      ...overrides,
    };
  }

  it('启动行 = 头像 + 名称 + 任务标题；同段状态轮询并入启动行；点击回调带实例 id', () => {
    const onOpen = vi.fn();
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-agent', state: 'running' },
      launch('s1', 'sa-1'),
      poll('c1', 'sa-1'),
    ];
    render(<MessageList items={items} onOpenSubagent={onOpen} />);
    const row = screen.getByTestId('agent-row');
    expect(row.querySelector('[data-testid="agent-face"]')).not.toBeNull();
    expect(screen.getByTestId('agent-name')).toHaveTextContent('file-header-check-2');
    // 任务标题取首个非空行
    expect(screen.getByTestId('agent-primary')).toHaveTextContent('查看报告开头几行');
    expect(screen.getByTestId('agent-primary')).not.toHaveTextContent('只读前 10 行');
    // 轮询卡并入启动行——主流不再有独立工具卡
    expect(screen.queryByTestId('tool-card')).toBeNull();
    expect(screen.queryByTestId('subagent-exchange')).toBeNull();
    fireEvent.click(screen.getByTestId('agent-row-head'));
    expect(onOpen).toHaveBeenCalledWith('sa-1');
  });

  it('未传点击回调时启动行只读（无按钮语义）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-agent-2', state: 'running' },
      launch('s9', 'sa-9'),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('agent-row-head').getAttribute('role')).toBeNull();
  });

  it('子代理在途且快照带当前工具：标题位切到子代理实时动作（参照 Dgn）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-agent-3', state: 'running' },
      launch('s2', 'sa-2'),
    ];
    render(
      <MessageList
        items={items}
        subagents={{
          'sa-2': snapshot({ id: 'sa-2', currentTool: 'read_file: ai-agent-调研报告.md' }),
        }}
      />,
    );
    const primary = screen.getByTestId('agent-primary');
    expect(primary).toHaveTextContent('正在读取 ai-agent-调研报告.md');
    expect(primary.getAttribute('data-live')).toBe('true');
    // 运行中不出状态标签（参照 Ggn showStatusLabel）
    expect(screen.queryByTestId('agent-status')).toBeNull();
  });

  it('快照状态驱动启动行：排队「等待中」/ 失败「执行失败」/ 已完成无标签', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-agent-4', state: 'running' },
      launch('s3', 'sa-3'),
    ];
    const { rerender } = render(
      <MessageList items={items} subagents={{ 'sa-3': snapshot({ status: 'queued' }) }} />,
    );
    expect(screen.getByTestId('agent-status')).toHaveTextContent('等待中');
    rerender(<MessageList items={items} subagents={{ 'sa-3': snapshot({ status: 'failed' }) }} />);
    expect(screen.getByTestId('agent-status')).toHaveTextContent('执行失败');
    rerender(
      <MessageList items={items} subagents={{ 'sa-3': snapshot({ status: 'completed' }) }} />,
    );
    expect(screen.queryByTestId('agent-status')).toBeNull();
  });

  it('启动调用在途（实时 started 无参数）：不出状态标签、标题位「正在启动」；回执到达后照常', () => {
    // 实时 tool_call_started 只有 callId + 工具名——任务与子代理状态都要等回执
    const inFlight: UiItem = {
      kind: 'tool',
      id: 's10',
      callId: 'call-s10',
      tool: 'start_subagent',
      status: 'running',
      summary: '',
    };
    const items: UiItem[] = [{ kind: 'turn_head', id: 'th-agent-6', state: 'running' }, inFlight];
    const { rerender } = render(<MessageList items={items} />);
    expect(screen.queryByTestId('agent-status')).toBeNull();
    expect(screen.getByTestId('agent-primary')).toHaveTextContent('正在启动');
    expect(screen.getByTestId('agent-face').getAttribute('data-face-state')).toBe('running');
    // 回执到达：名称 / 任务 / 排队状态一并落位
    rerender(<MessageList items={[items[0] as UiItem, launch('s10', 'sa-10')]} />);
    expect(screen.getByTestId('agent-name')).toHaveTextContent('file-header-check-2');
    expect(screen.getByTestId('agent-status')).toHaveTextContent('等待中');
  });

  it('无同段启动行的轮询（早前轮次启动的子代理）：会话族行带目标名与子代理状态', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-agent-5', state: 'running' },
      poll('c1', 'sa-old', 'completed'),
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('tool-subagent-target')).toHaveTextContent('file-header-check-2');
    expect(screen.getByTestId('tool-child-state')).toHaveTextContent('已完成');
    expect(screen.queryByTestId('agent-row')).toBeNull();
  });
});

describe('MessageList 思考行（参照 reasoning 行 Zkn/wOn/AOn）', () => {
  it('落定思考行：「思考 持续了 N 秒」可展开看全文', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-r1', state: 'running' },
      { kind: 'reasoning', id: 'r1', text: '先看看目录\n再决定', durationMs: 6400 },
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('reasoning-row').getAttribute('data-state')).toBe('complete');
    expect(screen.getByTestId('reasoning-label')).toHaveTextContent('思考');
    // 秒数向上取整、至少 1 秒（参照 Zkn）
    expect(screen.getByTestId('reasoning-duration')).toHaveTextContent('持续了 7 秒');
    expect(screen.queryByTestId('reasoning-body')).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('reasoning-head'));
    expect(screen.getByTestId('reasoning-body')).toHaveTextContent('先看看目录');
  });

  it('时长未知的落定思考行：「持续了几秒」（参照 durationFewSeconds）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-r2', state: 'running' },
      { kind: 'reasoning', id: 'r2', text: '想一想' },
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('reasoning-duration')).toHaveTextContent('持续了几秒');
  });

  it('流式思考行：「正在思考」渐变标签 + 末行 ticker（尾行跟随）', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-r3', state: 'running' },
      {
        kind: 'reasoning',
        id: 'r3',
        text: 'The user wants a report\nNow checking ports',
        streaming: true,
        startedAt: Date.now() - 2000,
      },
    ];
    render(<MessageList items={items} />);
    expect(screen.getByTestId('reasoning-row').getAttribute('data-state')).toBe('streaming');
    expect(screen.getByTestId('reasoning-label')).toHaveTextContent('正在思考');
    expect(screen.getByTestId('reasoning-label').className).toContain('gradient-text');
    // 收起态显示末行（流式正文不直接铺开）
    const ticker = screen.getByTestId('reasoning-ticker');
    expect(ticker).toHaveTextContent('Now checking ports');
    expect(ticker).not.toHaveTextContent('The user wants');
    expect(ticker.querySelector('[data-testid="rolling-text"]')).not.toBeNull();
    expect(screen.queryByTestId('reasoning-duration')).toBeNull();
  });

  it('流式思考行展开：实时计时「持续了 N 秒」+ 全文', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-r4', state: 'running' },
      {
        kind: 'reasoning',
        id: 'r4',
        text: '第一行\n第二行',
        streaming: true,
        startedAt: Date.now() - 3200,
      },
    ];
    render(<MessageList items={items} />);
    fireEvent.click(screen.getByTestId('reasoning-head'));
    expect(screen.getByTestId('reasoning-duration')).toHaveTextContent('持续了 4 秒');
    expect(screen.getByTestId('reasoning-body')).toHaveTextContent('第一行');
  });
});

describe('MessageList 显示思考过程开关（参照 settings.messageStreamShowReasoning）', () => {
  const setPref = (on: boolean): void => {
    localStorage.setItem('adk.showReasoning', on ? '1' : '0');
    window.dispatchEvent(new StorageEvent('storage', { key: 'adk.showReasoning' }));
  };
  afterEach(() => setPref(true));

  it('关闭时每轮只渲染首条思考行（在途思考行同滤）；拨回开即时恢复', () => {
    setPref(false);
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-p', state: 'running' },
      { kind: 'reasoning', id: 'r1', text: '第一步' },
      // 中间正文断开分组：两条思考行各自 single（不进摘要组，直接可数）
      { kind: 'message', id: 'a0', role: 'assistant', text: '中间正文' },
      { kind: 'reasoning', id: 'r2', text: '第二步', streaming: true },
    ];
    render(<MessageList items={items} />);
    expect(screen.getAllByTestId('reasoning-row')).toHaveLength(1);
    expect(screen.getByTestId('reasoning-row')).toHaveTextContent('第一步');
    // 设置页拨动（store 通知）——已挂载的会话页即时重算，不必刷新
    act(() => setPref(true));
    expect(screen.getAllByTestId('reasoning-row')).toHaveLength(2);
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
  /** jsdom 无布局：显式 mock 滚动几何 + 可写 scrollTop（按真浏览器口径钳制到
   * [0, scrollHeight - clientHeight]；虚拟器 scrollToEnd 走 Element.scrollTo，
   * jsdom 未实现，同样补上）。内容增高用可变高度源模拟（流式/图片测高/插行）。 */
  function mockScrollGeometry(
    el: HTMLElement,
    scrollHeight: number | (() => number),
    clientHeight: number,
  ) {
    let scrollTop = 0;
    const height = () => (typeof scrollHeight === 'function' ? scrollHeight() : scrollHeight);
    Object.defineProperty(el, 'scrollHeight', { get: height, configurable: true });
    Object.defineProperty(el, 'clientHeight', { get: () => clientHeight, configurable: true });
    Object.defineProperty(el, 'scrollTop', {
      get: () => scrollTop,
      set: (v: number) => {
        scrollTop = Math.max(0, Math.min(v, Math.max(0, height() - clientHeight)));
      },
      configurable: true,
    });
    Object.defineProperty(el, 'scrollTo', {
      configurable: true,
      writable: true,
      value: (opts: ScrollToOptions | number, y?: number) => {
        const top = typeof opts === 'number' ? (y ?? 0) : (opts.top ?? scrollTop);
        scrollTop = Math.max(0, Math.min(top, Math.max(0, height() - clientHeight)));
      },
    });
  }

  function baseItems(): UiItem[] {
    return [msgOf('m1'), tool('t1', 'shell', 'ok', { command: 'ls' })];
  }
  function msgOf(id: string): UiItem {
    return { kind: 'message', id, role: 'assistant', text: '内容' };
  }

  it('贴底时新内容自动滚到底', async () => {
    const geo = { sh: 1000 };
    const { rerender, container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500; // 贴底（max = 1000 - 500）
    fireEvent.scroll(el);
    geo.sh = 1400; // 新行内容增高
    rerender(<MessageList items={[...baseItems(), msgOf('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(900)); // max = 1400 - 500
  });

  it('读历史（非贴底）时不劫持滚动条', async () => {
    const geo = { sh: 1000 };
    const { rerender, container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500; // 先贴底（上一拍位置=底）
    fireEvent.scroll(el);
    el.scrollTop = 100; // 用户上翻——距底部 400px，在读历史
    fireEvent.scroll(el);
    geo.sh = 1400;
    rerender(<MessageList items={[...baseItems(), msgOf('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(100));
  });
});

describe('MessageList 滚动到底钮（Z1 对齐参照实现）', () => {
  /** jsdom 无布局：显式 mock 滚动几何 + 可写 scrollTop（真浏览器口径：钳到
   * [0, scrollHeight - clientHeight]）+ Element.scrollTo（虚拟器落底走 scrollTo）。 */
  function mockScrollGeometry(
    el: HTMLElement,
    scrollHeight: number | (() => number),
    clientHeight: number,
  ) {
    let scrollTop = 0;
    const height = () => (typeof scrollHeight === 'function' ? scrollHeight() : scrollHeight);
    Object.defineProperty(el, 'scrollHeight', { get: height, configurable: true });
    Object.defineProperty(el, 'clientHeight', { get: () => clientHeight, configurable: true });
    Object.defineProperty(el, 'scrollTop', {
      get: () => scrollTop,
      set: (v: number) => {
        scrollTop = Math.max(0, Math.min(v, Math.max(0, height() - clientHeight)));
      },
      configurable: true,
    });
    Object.defineProperty(el, 'scrollTo', {
      configurable: true,
      writable: true,
      value: (opts: ScrollToOptions | number, y?: number) => {
        const top = typeof opts === 'number' ? (y ?? 0) : (opts.top ?? scrollTop);
        scrollTop = Math.max(0, Math.min(top, Math.max(0, height() - clientHeight)));
      },
    });
  }
  function msgOf(id: string): UiItem {
    return { kind: 'message', id, role: 'assistant', text: '内容' };
  }
  function baseItems(): UiItem[] {
    return [msgOf('m1'), tool('t1', 'shell', 'ok', { command: 'ls' })];
  }
  /** 贴底 → 用户上翻离底（>80px 阈值）——旧状态机里 stick 断开的真实序列。 */
  function scrollAwayFromBottom(el: HTMLElement) {
    el.scrollTop = 500; // 贴底（max = 1000 - 500）
    fireEvent.scroll(el);
    el.scrollTop = 100; // 用户上翻：距底 400px
    fireEvent.scroll(el);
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
    scrollAwayFromBottom(el);
    const btn = screen.getByTestId('scroll-to-bottom');
    expect(btn).toBeInTheDocument();
    // 毛玻璃形态锚：圆角 + 模糊
    expect(btn.className).toContain('rounded-full');
    expect(btn.className).toContain('backdrop-blur');
  });

  it('点击回底钮：scrollTop 到流末、贴底粘滞恢复、钮隐没', async () => {
    const geo = { sh: 1000 };
    const { container, rerender } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, () => geo.sh, 500);
    scrollAwayFromBottom(el);
    fireEvent.click(screen.getByTestId('scroll-to-bottom'));
    expect(el.scrollTop).toBe(500); // 流末（max = 1000 - 500）
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    // 回底后贴底粘滞恢复：后续内容增高继续自动跟随
    geo.sh = 1400;
    rerender(<MessageList items={[...baseItems(), msgOf('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(900));
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
  });

  it('run 在途时圆钮挂 conic 旋转描边类（motion-safe 降级内联）', () => {
    const { container } = render(<MessageList items={baseItems()} running />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    scrollAwayFromBottom(el);
    const btn = screen.getByTestId('scroll-to-bottom');
    expect(btn).toHaveAttribute('data-running', 'true');
    expect(btn.className).toContain('conic-gradient');
  });

  it('空闲 run 无 conic 描边类', () => {
    const { container } = render(<MessageList items={baseItems()} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockScrollGeometry(el, 1000, 500);
    scrollAwayFromBottom(el);
    expect(screen.getByTestId('scroll-to-bottom').className).not.toContain('conic-gradient');
  });
});

// ---- item 313：贴底跟随状态机（贴底续贴 / 上翻断开 / 回底重贴 / 展开收起再贴） ----
describe('MessageList 贴底跟随状态机（item 313）', () => {
  /** jsdom 无布局：mock 滚动几何（真浏览器口径钳制）+ Element.scrollTo。 */
  function mockGeometry(el: HTMLElement, getSh: () => number, ch: number) {
    let top = 0;
    Object.defineProperty(el, 'scrollHeight', { get: getSh, configurable: true });
    Object.defineProperty(el, 'clientHeight', { get: () => ch, configurable: true });
    Object.defineProperty(el, 'scrollTop', {
      get: () => top,
      set: (v: number) => {
        top = Math.max(0, Math.min(v, Math.max(0, getSh() - ch)));
      },
      configurable: true,
    });
    Object.defineProperty(el, 'scrollTo', {
      configurable: true,
      writable: true,
      value: (opts: ScrollToOptions | number, y?: number) => {
        const t = typeof opts === 'number' ? (y ?? 0) : (opts.top ?? top);
        top = Math.max(0, Math.min(t, Math.max(0, getSh() - ch)));
      },
    });
  }
  const msg = (id: string, role: 'user' | 'assistant' = 'assistant'): UiItem => ({
    kind: 'message',
    id,
    role,
    text: `内容 ${id}`,
  });

  it('内容增高续贴：贴底态下新行/流式增高后自动回底（不靠点击回底钮）', async () => {
    const geo = { sh: 1000 };
    const { container, rerender } = render(<MessageList items={[msg('m1')]} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500;
    fireEvent.scroll(el);
    // 连续三拍追加/增高：每拍都应回到流末（1300/1700/2600 - 视口 500）
    const steps: [number, UiItem[]][] = [
      [1300, [msg('m1'), msg('m2')]],
      [1700, [msg('m1'), msg('m2'), msg('m3')]],
      [2600, [msg('m1'), msg('m2'), msg('m3'), msg('m4')]],
    ];
    for (const [sh, items] of steps) {
      geo.sh = sh;
      rerender(<MessageList items={items} />);
      // 同步断言（rerender 的 act 已刷完布局效应——跟随落底是同步写）
      expect(el.scrollTop).toBe(sh - 500);
    }
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
  });

  it('行高测量补偿续贴：虚拟器收到行高变化（图片/缩略图加载测高）后仍回底', async () => {
    const instances: {
      targets: Element[];
      cb: ResizeObserverCallback;
      disconnected: boolean;
    }[] = [];
    class RoStub {
      targets: Element[] = [];
      private inst: { targets: Element[]; cb: ResizeObserverCallback; disconnected: boolean };
      constructor(cb: ResizeObserverCallback) {
        this.inst = { targets: this.targets, cb, disconnected: false };
        instances.push(this.inst);
      }
      observe(el: Element) {
        this.targets.push(el);
      }
      unobserve() {}
      disconnect() {
        this.inst.disconnected = true;
      }
    }
    vi.stubGlobal('ResizeObserver', RoStub);
    try {
      const geo = { sh: 1000 };
      const { container } = render(<MessageList items={[msg('m1'), msg('m2')]} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      mockGeometry(el, () => geo.sh, 500);
      el.scrollTop = 500;
      fireEvent.scroll(el);
      // 图片加载完成：最后一行从估算高变为实际 380px，流总高随之增高
      geo.sh = 1380;
      const row = container.querySelector('[data-index="1"]') as HTMLElement;
      expect(row).not.toBeNull();
      const inst = instances.find((i) => !i.disconnected && i.targets.includes(row));
      expect(inst).toBeTruthy();
      act(() => {
        inst!.cb(
          [
            {
              target: row,
              borderBoxSize: [{ blockSize: 380, inlineSize: 800 }],
            } as unknown as ResizeObserverEntry,
          ],
          {} as ResizeObserver,
        );
      });
      await waitFor(() => expect(el.scrollTop).toBe(880)); // 1380 - 500
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('上翻断开：用户上翻离底 > 阈值后，新内容增高不拉回，出现滚动到底钮', async () => {
    const geo = { sh: 1000 };
    const { container, rerender } = render(<MessageList items={[msg('m1')]} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500;
    fireEvent.scroll(el); // 贴底
    el.scrollTop = 100; // 用户上翻：距底 400px
    fireEvent.scroll(el);
    expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
    geo.sh = 1600;
    rerender(<MessageList items={[msg('m1'), msg('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(100)); // 不劫持
    expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
  });

  it('回底重贴：点滚动到底钮回末重贴，后续增高继续跟随', async () => {
    const geo = { sh: 1000 };
    const { container, rerender } = render(<MessageList items={[msg('m1')]} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500;
    fireEvent.scroll(el);
    el.scrollTop = 100;
    fireEvent.scroll(el);
    fireEvent.click(screen.getByTestId('scroll-to-bottom'));
    expect(el.scrollTop).toBe(500);
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    geo.sh = 1500;
    rerender(<MessageList items={[msg('m1'), msg('m2')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(1000)); // 1500 - 500
  });

  it('收起展开工作过程（行高变化）：贴底态展开/收起后仍在流末、无回底钮、不抖动', async () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-stick', state: 'done', durationMs: 9000 },
      msg('u1', 'user'),
      tool('t1', 'shell', 'ok', { command: 'ls' }),
      msg('a1'),
    ];
    // scrollHeight 随 turn-block 是否在场变化（展开 +300px 实际行高）
    const { container } = render(<MessageList items={items} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockGeometry(
      el,
      () => 1000 + (document.querySelector('[data-testid="turn-block"]') ? 300 : 0),
      500,
    );
    el.scrollTop = 500;
    fireEvent.scroll(el);
    // 展开：行高 40 → 340（+300）
    fireEvent.click(screen.getByRole('button', { name: '展开本轮工作过程' }));
    expect(el.scrollTop).toBe(800); // 1300 - 500
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    // 收起：回到 500
    fireEvent.click(screen.getByRole('button', { name: '收起本轮工作过程' }));
    expect(el.scrollTop).toBe(500);
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
  });

  it('旧实现竞态回归锁：程序化落底写入触发的滚动事件晚到且内容已再增高，不误断粘滞', async () => {
    const geo = { sh: 1000 };
    const { container, rerender } = render(<MessageList items={[msg('m1')]} />);
    const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
    mockGeometry(el, () => geo.sh, 500);
    el.scrollTop = 500;
    fireEvent.scroll(el); // 贴底（上一拍位置 = 500）
    // 新行插入：跟随效应写底（此刻内容 1200 → top = 700）
    geo.sh = 1200;
    rerender(<MessageList items={[msg('m1'), msg('m2')]} />);
    expect(el.scrollTop).toBe(700);
    // 写入之后、滚动事件派发之前内容再长高 700px（图片测高/流式字节）——
    // 旧实现按当前 scrollHeight 采样读成「离底 700px」→ 误判用户上翻 → stick 永久断开
    geo.sh = 1900;
    fireEvent.scroll(el);
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    // 再来一拍内容变化：仍贴底跟随（旧实现在此停在 700）
    geo.sh = 2100;
    rerender(<MessageList items={[msg('m1'), msg('m2'), msg('m3')]} />);
    await waitFor(() => expect(el.scrollTop).toBe(1600)); // 2100 - 500
    expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
  });

  // ---- 评审 L1：轮次导航离底判定（短会话 max=0 不留幽灵钮；落点贴底不闪钮）----
  describe('轮次导航贴底口径（评审 L1）', () => {
    let originalOffsets: PropertyDescriptor | undefined;
    beforeEach(() => {
      originalOffsets = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
      Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
        configurable: true,
        get(this: HTMLElement) {
          return this.hasAttribute('data-index') ? 100 : (originalOffsets?.get?.call(this) ?? 0);
        },
      });
    });
    afterEach(() => {
      if (originalOffsets) {
        Object.defineProperty(HTMLElement.prototype, 'offsetHeight', originalOffsets);
      }
    });
    /** 虚拟器 sizer 高度（内联 style.height = getTotalSize()）——与真实 DOM
     * scrollHeight 同口径，保证 mock 的流总高与虚拟测量一致。 */
    const sizerHeight = (el: HTMLElement) =>
      Number.parseFloat((el.firstElementChild as HTMLElement | null)?.style.height ?? '0') || 0;

    it('短会话（max=0 不可滚动）点轮次导航：不显幽灵回底钮、贴底粘滞保持（后续增高仍跟随）', () => {
      const geo = { sh: 500 }; // clientHeight = 500 → max = 0（内容不足一屏）
      const items: UiItem[] = [msg('u1', 'user'), msg('a1')];
      const { container, rerender } = render(<MessageList items={items} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      mockGeometry(el, () => geo.sh, 500);
      // 点轮次导航：跳转落点 0 与当前 scrollTop 0 同值——scrollToIndex 写同值不触发
      // scroll 事件（旧窄修前无条件 setAtBottom(false) 会留下常驻幽灵钮）
      rerender(<MessageList items={items} turnJump={{ msgId: 'u1', seq: 1 }} />);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      // 粘滞仍为 true：后续内容增高自动回底（若 pinnedRef 停在 false 则停在 0）
      geo.sh = 1200;
      rerender(
        <MessageList
          items={[msg('u1', 'user'), msg('a1'), msg('a2'), msg('a3')]}
          turnJump={{ msgId: 'u1', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(700); // 1200 - 500
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    });

    it('长会话点轮次跳转到贴底窗口内：落点钳到流末，不显钮、保持贴底', () => {
      const longItems: UiItem[] = Array.from({ length: 28 }, (_, i) => msg(`m${i + 1}`));
      longItems.push(msg('u-last', 'user'), msg('a-last'));
      const { container, rerender } = render(<MessageList items={longItems} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      mockGeometry(el, () => sizerHeight(el), 500);
      expect(sizerHeight(el)).toBeGreaterThan(500);
      el.scrollTop = el.scrollHeight - 500; // 贴底
      fireEvent.scroll(el);
      expect(el.scrollTop).toBeGreaterThan(80);
      // 跳到倒数第二个用户轮（行 28，align start：目标 start 已越过 max → 钳到流末）
      rerender(<MessageList items={longItems} turnJump={{ msgId: 'u-last', seq: 1 }} />);
      expect(el.scrollTop).toBe(el.scrollHeight - 500);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      // 落点在贴底窗口内 → 粘滞保持：后续追加仍跟随到新的流末
      rerender(
        <MessageList
          items={[...longItems, msg('a-more')]}
          turnJump={{ msgId: 'u-last', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(sizerHeight(el) - 500);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    });

    it('长会话点轮次跳到远离底部：显钮并断开粘滞（新内容不拉回）', () => {
      // 12 个完整轮次（user + assistant，各带隐式状态头）——全部恒显、行数充足
      const longItems: UiItem[] = [];
      for (let i = 1; i <= 12; i += 1) {
        longItems.push(msg(`u${i}`, 'user'), msg(`a${i}`));
      }
      const { container, rerender } = render(<MessageList items={longItems} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      mockGeometry(el, () => sizerHeight(el), 500);
      expect(sizerHeight(el)).toBeGreaterThan(500);
      el.scrollTop = el.scrollHeight - 500; // 贴底
      fireEvent.scroll(el);
      const bottom = el.scrollTop;
      expect(bottom).toBeGreaterThan(80);
      rerender(<MessageList items={longItems} turnJump={{ msgId: 'u1', seq: 1 }} />);
      // 跳到首个用户轮：落点确离底 > 阈值 → 出钮、粘滞断开
      const jumped = el.scrollTop;
      expect(bottom - jumped).toBeGreaterThan(80);
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
      fireEvent.scroll(el); // 跳转写入落地的 scroll 事件（真浏览器异步派发）
      // 跳转离底后不劫持：内容增高仍停在跳转落点
      rerender(
        <MessageList
          items={[...longItems, msg('u13', 'user'), msg('a13')]}
          turnJump={{ msgId: 'u1', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(jumped);
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
    });

    // ---- item 318：评审 Obs-a / Obs-b 补强（重贴分支 + 阈值中段判别）----
    /** 4 个简单轮次（u/隐式头/最终正文/操作条 = 4 行/轮，共 16 行；offsetHeight 桩
     *  每行 100 → 流总高 1600）。用户行固定落在行 0/4/8/12（start=0/400/800/1200）。 */
    const fourTurns = (): UiItem[] => {
      const out: UiItem[] = [];
      for (let i = 1; i <= 4; i += 1) out.push(msg(`u${i}`, 'user'), msg(`a${i}`));
      return out;
    };

    it('Obs-a 非贴底用户点轮次跳到贴底窗口内：立即重贴（钮即时隐没）并恢复后续跟随', () => {
      const items = fourTurns();
      const { container, rerender } = render(<MessageList items={items} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      // 前置：4 轮 16 行全量实测 100 → 总高 1600；u4 行 12（start=1200）
      expect(sizerHeight(el)).toBe(1600);
      expect((container.querySelector('#msg-6') as HTMLElement).getAttribute('data-index')).toBe(
        '12',
      );
      mockGeometry(el, () => sizerHeight(el), 500); // maxOffset = 1600 - 500 = 1100
      el.scrollTop = 1100; // 先贴底
      fireEvent.scroll(el);
      // 用户上翻离底：断开粘滞、出现滚动到底钮（pinnedRef=false）
      el.scrollTop = 100;
      fireEvent.scroll(el);
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
      // 点轮次导航跳到末轮用户消息 u4：start=1200 被钳到 maxOffset=1100（gap=0，在贴底窗口内）
      rerender(<MessageList items={items} turnJump={{ msgId: 'u4', seq: 1 }} />);
      // 重贴分支 else if (!pinnedRef.current)：立即恢复贴底粘滞、钮即时隐没、落点=流末
      expect(el.scrollTop).toBe(1100);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      // 落点写入触发的异步 scroll 事件（真浏览器口径）：gap=0 near，粘滞保持
      fireEvent.scroll(el);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      // 后续追加仍跟随到新流末（pinnedRef 若停在 false 会停在 1100 不跟随）
      rerender(
        <MessageList
          items={[...items, msg('u5', 'user'), msg('a5')]}
          turnJump={{ msgId: 'u4', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(sizerHeight(el) - 500);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    });

    it('Obs-b 阈值中段：落点距底 gap≈40（<80）判贴底——不显钮、粘滞保持、后续仍跟随', () => {
      const items = fourTurns();
      const { container, rerender } = render(<MessageList items={items} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      expect(sizerHeight(el)).toBe(1600);
      expect((container.querySelector('#msg-4') as HTMLElement).getAttribute('data-index')).toBe(
        '8',
      );
      // 目标 u3 行 8（start=800）；clientHeight=760 → maxOffset=840 → 落点距底 gap=40
      mockGeometry(el, () => sizerHeight(el), 760);
      el.scrollTop = 840; // 贴底
      fireEvent.scroll(el);
      rerender(<MessageList items={items} turnJump={{ msgId: 'u3', seq: 1 }} />);
      // gap=40 ≤ 80 → 仍在贴底窗口内：不显回底钮（落点写入的 scroll 事件到达前也不闪）
      expect(el.scrollTop).toBe(800);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      fireEvent.scroll(el); // 落点写入的 scroll 事件：gap=40 near，不误断
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
      // 粘滞保持：后续追加仍跟随到新流末（若阈值改小到 <40 判离底则钮出现且不跟随）
      rerender(
        <MessageList
          items={[...items, msg('u5', 'user'), msg('a5')]}
          turnJump={{ msgId: 'u3', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(sizerHeight(el) - 760);
      expect(screen.queryByTestId('scroll-to-bottom')).not.toBeInTheDocument();
    });

    it('Obs-b 阈值中段：落点距底 gap≈100（>80）判离底——显钮、断开粘滞、后续不拉回', () => {
      const items = fourTurns();
      const { container, rerender } = render(<MessageList items={items} />);
      const el = container.querySelector('[data-testid="message-list"]') as HTMLElement;
      expect(sizerHeight(el)).toBe(1600);
      expect((container.querySelector('#msg-4') as HTMLElement).getAttribute('data-index')).toBe(
        '8',
      );
      // 目标 u3 行 8（start=800）；clientHeight=700 → maxOffset=900 → 落点距底 gap=100
      mockGeometry(el, () => sizerHeight(el), 700);
      el.scrollTop = 900; // 贴底
      fireEvent.scroll(el);
      rerender(<MessageList items={items} turnJump={{ msgId: 'u3', seq: 1 }} />);
      // gap=100 > 80 → 确离底：显钮、落点 800
      expect(el.scrollTop).toBe(800);
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
      fireEvent.scroll(el); // 落点写入的 scroll 事件：不 near，维持断开
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
      // 断开粘滞：后续追加不拉回（若阈值改大到 ≥100 判贴底则钮不出现且会被拉回）
      rerender(
        <MessageList
          items={[...items, msg('u5', 'user'), msg('a5')]}
          turnJump={{ msgId: 'u3', seq: 1 }}
        />,
      );
      expect(el.scrollTop).toBe(800);
      expect(screen.getByTestId('scroll-to-bottom')).toBeInTheDocument();
    });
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
    expect(bubble.compareDocumentPosition(working) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('空流在途：不出空态引导，状态行兜底渲染（分屏面板刚打开、子会话事件未到）', () => {
    render(<MessageList items={[]} running runningSince={Date.now() - 3_000} />);
    expect(screen.queryByTestId('message-list-empty')).not.toBeInTheDocument();
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent('工作中');
    expect(screen.getByTestId('turn-working-elapsed')).toHaveTextContent(/^[34] 秒$/);
  });

  it('runningSince 注入：状态行实时计时（面板按子代理快照 createdAt 注入起点）', () => {
    render(<MessageList items={[userMsg('m1')]} running runningSince={Date.now() - 125_000} />);
    expect(screen.getByTestId('turn-working-elapsed')).toHaveTextContent(/2 分 [56] 秒/);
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
    if (el.querySelector('[data-testid="turn-block"]')) return 340;
    if (el.querySelector('[data-testid="turn-head"]')) return 40;
    if (el.querySelector('[data-testid="user-bubble"]')) return 80;
    if (el.querySelector('[data-testid="tool-group-head"]')) return 300;
    if (el.querySelector('[data-testid="assistant-body"]')) return 120;
    if (el.querySelector('[data-testid="turn-actions"]')) return 44;
    return 60;
  };
  beforeEach(() => {
    original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get(this: HTMLElement) {
        return this.hasAttribute('data-index') ? rowHeight(this) : (original?.get?.call(this) ?? 0);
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
    // 收起态：问一 80 / 状态头 40 / 答一 120 / 操作条 44 × 两轮
    const before = positions(container);
    expect(before.map((r) => r.top)).toEqual([0, 80, 120, 240, 284, 364, 404, 524]);
    expect(before.map((r) => r.msgId)).toEqual([
      'msg-0',
      '',
      'msg-5',
      '',
      'msg-6',
      '',
      'msg-8',
      '',
    ]);
    fireEvent.click(screen.getAllByTestId('turn-head')[0]?.querySelector('button') as HTMLElement);
    // 展开后状态头行原位换为整体块（340 = 头 40 + 工具组 300）：其后各行整体后移
    // 300——落位与自身高度一致
    const after = positions(container);
    //   问一 80 / 整体块 340 / 答一 120 / 操作条 44 / 问二 80 / 状态头 40 / 答二 120 / 操作条 44
    expect(after.map((r) => r.top)).toEqual([0, 80, 420, 540, 584, 664, 704, 824]);
    expect(after.map((r) => r.msgId)).toEqual(['msg-0', '', 'msg-5', '', 'msg-6', '', 'msg-8', '']);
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

describe('MessageList 行距口径（参照实现盒模型，真机参考帧逐像素校准）', () => {
  const msgItem = (id: string, role: 'user' | 'assistant', text: string): UiItem => ({
    kind: 'message',
    id,
    role,
    text,
  });
  /** 展开态记忆是模块级 Map——按段 id 点击状态头展开（每用例独立 id）。 */
  const rowClasses = (container: HTMLElement) =>
    [...container.querySelectorAll('[data-testid="turn-row"]')].map((r) => r.className.trim());

  it('TurnRow 行距类：轮次首行 pt-14 / 段内兄弟 pt-5 / 相邻工作行 pt-4 / 流尾状态行 pt-3', () => {
    const { container, unmount } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s1', state: 'done', durationMs: 9000 },
          msgItem('u1', 'user', '问'),
          tool('s1', 'read_file', 'ok', { path: 'a.rs' }),
          tool('s2', 'shell', 'ok', { command: 'ls' }),
          tool('s3', 'read_file', 'ok', { path: 'b.rs' }),
          msgItem('a1', 'assistant', '最终答复'),
        ]}
      />,
    );
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    // u1 / 整体块（状态头 + 工具组同卡）/ 最终答复 / 段尾操作条
    //（用户输入行之外的行带 content-col——列宽规则，见下一用例）
    expect(rowClasses(container)).toEqual([
      'pt-14',
      'pt-5 content-col',
      'pt-5 content-col',
      'pt-5 pb-5 content-col',
    ]);
    unmount();
    // 不成组的相邻工具卡：工作行之间 16px
    const { container: c2, unmount: u2 } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s2', state: 'done', durationMs: 9000 },
          msgItem('u1', 'user', '问'),
          tool('q1', 'ask_user', 'ok'),
          tool('q2', 'ask_user', 'ok'),
          msgItem('a1', 'assistant', '最终答复'),
        ]}
      />,
    );
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    // 展开态历史收进内嵌块：两行独立卡同入一块（块单行承载——逐卡行距由块内
    // gap 承担，TurnRow 层不再逐卡落位）
    expect(rowClasses(c2)).toEqual([
      'pt-14',
      'pt-5 content-col',
      'pt-5 content-col',
      'pt-5 pb-5 content-col',
    ]);
    const block2 = screen.getByTestId('turn-block');
    expect(block2.querySelectorAll('[data-testid="tool-card"]')).toHaveLength(2);
    u2();
    // 运行中：流尾工作状态行是 loading slot
    const { container: c3 } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s3', state: 'running' },
          msgItem('u1', 'user', '问'),
          tool('q1', 'ask_user', 'ok'),
        ]}
        running
      />,
    );
    expect(rowClasses(c3)).toEqual(['pt-14', 'pt-5 content-col', 'pt-3 pb-5 content-col']);
    // 运行中且最新正文已完成：正文 → 其后工具行 20px（不被动条撑开）、工具行 →
    // 工作状态行 12px；运行中不挂操作条（参照 Rvt：在途轮次 w 恒空）——工作状态行
    // 即段尾末行
    const { container: c4 } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s6', state: 'running' },
          msgItem('u1', 'user', '问'),
          msgItem('a1', 'assistant', '正文已完成'),
          tool('q1', 'ask_user', 'running'),
        ]}
        running
      />,
    );
    expect(rowClasses(c4)).toEqual([
      'pt-14',
      'pt-5 content-col',
      'pt-5 content-col',
      'pt-3 pb-5 content-col',
    ]);
    expect(
      [...c4.querySelectorAll('[data-testid="turn-row"]')].map((r) => r.getAttribute('data-role')),
    ).toEqual(['user', 'final', 'history', 'final']);
    expect(c4.querySelector('[data-testid="turn-actions"]')).toBeNull();
  });

  it('列宽：轮次内除用户输入行外都挂 content-col（宽屏内容收到 2/3，用户裁定）；用户气泡行不挂（仍贴右缘）', () => {
    // 规则本体在 index.css（jsdom 不跑布局，这里断言挂载面：哪些行收、哪些不收）
    const { container } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-c1', state: 'done', durationMs: 9000 },
          msgItem('u1', 'user', '问'),
          tool('g1', 'glob_files', 'ok', { pattern: '**/*' }),
          msgItem('a1', 'assistant', '最终答复'),
        ]}
      />,
    );
    const contentRows = (c: HTMLElement) =>
      [...c.querySelectorAll<HTMLElement>('[data-testid="turn-row"]')].filter(
        (r) => r.getAttribute('data-role') !== 'user',
      );
    // 用户输入行（状态头之前）不收
    const userRows = [
      ...container.querySelectorAll<HTMLElement>('[data-testid="turn-row"]'),
    ].filter((r) => r.getAttribute('data-role') === 'user');
    expect(userRows).toHaveLength(1);
    expect(userRows[0]?.className).not.toContain('content-col');
    // 收起态：状态头 / 最新正文 / 段尾操作条都收
    const collapsed = contentRows(container);
    expect(collapsed.map((r) => r.getAttribute('data-role'))).toEqual(['head', 'final', 'final']);
    expect(collapsed.every((r) => r.className.includes('content-col'))).toBe(true);
    // 展开历史：折进去的工作行（工具）同样收——整轮内容右缘对齐
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    const expanded = contentRows(container);
    // 展开态整体块（角色 head，列宽随块挂载）+ 最新正文 + 操作条
    expect(expanded.map((r) => r.getAttribute('data-role'))).toEqual(['head', 'final', 'final']);
    expect(expanded.every((r) => r.className.includes('content-col'))).toBe(true);
  });

  it('轮次内消息行自身不留白（无 py-2，行距全归 TurnRow）；轮次外平铺行保留 py-2', () => {
    const { container, unmount } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s4', state: 'done', durationMs: 9000 },
          msgItem('u1', 'user', '问'),
          msgItem('a1', 'assistant', '最终答复'),
        ]}
      />,
    );
    expect(container.querySelector('[data-testid="message-user"]')?.className).not.toContain(
      'py-2',
    );
    expect(container.querySelector('[data-testid="message-assistant"]')?.className).not.toContain(
      'py-2',
    );
    unmount();
    const { container: lead } = render(
      <MessageList items={[msgItem('a1', 'assistant', '无轮次头的旧会话平铺行')]} />,
    );
    expect(lead.querySelector('[data-testid="message-assistant"]')?.className).toContain('py-2');
  });

  it('轮次操作条挂段尾独立行（参照 Ykn 是轮次容器末位子项）：整轮一条、随本轮任意行悬停显形；正文行内不挂', async () => {
    const { container } = render(
      <MessageList
        items={[
          { kind: 'turn_head', id: 'th-s5', state: 'done', durationMs: 9000 },
          msgItem('u1', 'user', '问'),
          tool('w1', 'ask_user', 'ok'),
          msgItem('a1', 'assistant', '中间说明'),
          tool('w2', 'ask_user', 'ok'),
          msgItem('a2', 'assistant', '最终答复'),
        ]}
      />,
    );
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    const rows = [...container.querySelectorAll<HTMLElement>('[data-testid="message-assistant"]')];
    expect(rows.map((r) => r.textContent)).toEqual(['中间说明', '最终答复']);
    // 正文行内一律不挂（中间正文是 work item——参照 hideAssistantActions；最新正文的
    // 操作条是段尾行）——正文 → 其后工具行不被动条撑开
    expect(
      container.querySelectorAll(
        '[data-testid="message-assistant"] [data-testid="message-actions"]',
      ),
    ).toHaveLength(0);
    // 段尾操作条整轮一条：轮次末行、上距 20px（section gap-5）
    const turnRows = [...container.querySelectorAll<HTMLElement>('[data-testid="turn-row"]')];
    const actions = container.querySelector<HTMLElement>('[data-testid="turn-actions"]');
    expect(container.querySelectorAll('[data-testid="turn-actions"]')).toHaveLength(1);
    expect(turnRows.at(-1)?.contains(actions)).toBe(true);
    expect(turnRows.at(-1)?.className).toMatch(/(^|\s)pt-5(\s|$)/);
    // 缺省隐藏（opacity-0——占位恒在流内，显隐不挤动布局）
    expect(actions?.className).toMatch(/(^|\s)opacity-0(\s|$)/);
    // 悬停本轮任意行（中间正文行）→ 显形（参照 group-hover/assistant-turn）
    fireEvent.pointerOver(rows[0] as HTMLElement);
    expect(container.querySelector('[data-testid="turn-actions"]')?.className).toMatch(
      /(^|\s)opacity-100(\s|$)/,
    );
    // 离开消息区 → 收起
    fireEvent.pointerLeave(screen.getByTestId('message-list'));
    expect(container.querySelector('[data-testid="turn-actions"]')?.className).toMatch(
      /(^|\s)opacity-0(\s|$)/,
    );
    // 复制的是最新正文
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    fireEvent.click(
      container.querySelector(
        '[data-testid="turn-actions"] [data-testid="msg-copy-btn"]',
      ) as HTMLElement,
    );
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('最终答复'));
    // 用户行操作条仍在气泡下 mt-1
    const userActions = container.querySelector(
      '[data-testid="message-user"] [data-testid="message-actions"]',
    );
    expect(userActions?.className).toMatch(/(^|\s)mt-1(\s|$)/);
  });
});

describe('MessageList 同批通知来源组（三个合成一个）', () => {
  const msg = (overrides: Partial<Extract<UiItem, { kind: 'message' }>>): UiItem => ({
    kind: 'message',
    id: 'm',
    role: 'user',
    text: '',
    ...overrides,
  });
  const ts = (id: string, role: 'user' | 'assistant', text: string, at: string): UiItem => ({
    kind: 'message',
    id,
    role,
    text,
    timestamp: at,
  });
  function burstItems(): UiItem[] {
    return [
      { kind: 'turn_head', id: 'th1', state: 'done', durationMs: 45_000 },
      msg({ role: 'user', text: '问' }),
      msg({ role: 'assistant', text: '已派出' }),
      ts(
        'n1',
        'user',
        '[sub-agent concepts (id-1) completed · run r] 通知',
        '2026-12-10T03:38:15.000Z',
      ),
      tool('t1', 'glob_files'),
      ts('a2', 'assistant', '调研完成：汇总报告', '2026-12-10T03:39:04.000Z'),
      ts(
        'n2',
        'user',
        '[sub-agent frameworks (id-2) completed · run r] 通知',
        '2026-12-10T03:39:04.300Z',
      ),
      ts('a3', 'assistant', '这是 frameworks 的完成通知', '2026-12-10T03:39:08.000Z'),
      ts(
        'n3',
        'user',
        '[sub-agent trends (id-3) completed · run r] 通知',
        '2026-12-10T03:39:08.300Z',
      ),
      ts('a4', 'assistant', '这是 trends 的完成通知', '2026-12-10T03:39:12.000Z'),
    ];
  }

  it('来源组恒为汇总行「✓ N 个子智能体 · 已工作 N 秒」：点开只露工作过程，头不换（用户裁定）', () => {
    render(<MessageList items={burstItems()} />);
    // 收起（默认）：汇总行
    expect(screen.queryAllByTestId('turn-head-source')).toHaveLength(0);
    const toggle = screen.getByRole('button', { name: '展开本轮工作过程' });
    expect(toggle).toHaveTextContent('3 个子智能体');
    // 整轮时长 = 首来源轮跨度（03:38:15 → 03:39:04 = 49 秒）
    expect(toggle).toHaveTextContent('已工作 49 秒');
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    // 点开：头保持汇总行（不铺单个名单——名单在悬停标题/活动面板），
    // 整体块露出工作过程（实质轮的工具卡）
    fireEvent.click(toggle);
    const block = screen.getByTestId('turn-block');
    expect(block.querySelector('button')).toHaveTextContent('3 个子智能体');
    expect(screen.queryAllByTestId('turn-head-source')).toHaveLength(0);
    expect(block.querySelector('[data-testid="tool-card"]')).not.toBeNull();
    // 名单在悬停标题
    expect(block.querySelector('button span[title]')?.getAttribute('title')).toContain('concepts');
    // 再点收回
    fireEvent.click(screen.getByRole('button', { name: '收起本轮工作过程' }));
    expect(screen.queryByTestId('turn-block')).toBeNull();
    expect(screen.getByRole('button', { name: '展开本轮工作过程' })).toHaveTextContent(
      '3 个子智能体',
    );
  });

  it('合成行带失败计数（失败来源不丢信号）', () => {
    const items = burstItems().map((it) =>
      it.kind === 'message' && it.id === 'n2'
        ? { ...it, text: '[sub-agent frameworks (id-2) failed · run r] 通知' }
        : it,
    );
    render(<MessageList items={items} />);
    expect(screen.getByRole('button', { name: '展开本轮工作过程' })).toHaveTextContent('失败 1');
  });
});

describe('MessageList 展开态折叠历史内嵌块（用户裁定：展开的历史与最终正文分区）', () => {
  const msgItem = (id: string, role: 'user' | 'assistant', text: string): UiItem => ({
    kind: 'message',
    id,
    role,
    text,
  });
  it('默认收起无块；点状态头展开收进圆角淡底块，最终正文在块外', () => {
    const items: UiItem[] = [
      { kind: 'turn_head', id: 'th-b1', state: 'done', durationMs: 45_000 },
      msgItem('u1', 'user', '问'),
      tool('t1', 'read_file', 'ok', { path: 'a.rs' }),
      tool('t2', 'shell', 'ok', { command: 'ls' }),
      msgItem('a1', 'assistant', '最终回答'),
    ];
    render(<MessageList items={items} />);
    expect(screen.queryByTestId('turn-block')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '展开本轮工作过程' }));
    const block = screen.getByTestId('turn-block');
    expect(block).toBeInTheDocument();
    expect(block.querySelectorAll('[data-testid="tool-card"]')).toHaveLength(2);
    // 最终正文在块外（分区清晰——用户裁定「看不出块」）
    expect(screen.getByText('最终回答').closest('[data-testid="turn-block"]')).toBeNull();
    // 再点收回：块退场
    fireEvent.click(screen.getByRole('button', { name: '收起本轮工作过程' }));
    expect(screen.queryByTestId('turn-block')).toBeNull();
  });
});

// ---- item 282 A-1/A-2：完成轮收起态图片媒体行恒显（零操作见缩略图） ----
describe('MessageList 完成轮图片媒体行折叠豁免（item 282 A-1/A-2）', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });
  const finalMsg: UiItem = { kind: 'message', id: 'a1', role: 'assistant', text: '已生成图片' };
  const userMsg: UiItem = { kind: 'message', id: 'u1', role: 'user', text: '帮我裁一张图' };
  const head: UiItem = { kind: 'turn_head', id: 'th1', state: 'done', durationMs: 12_000 };

  it('完成轮不展开「已工作 N 秒」：图片产物卡 + 缩略图直接可见', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
      }),
    );
    const items: UiItem[] = [
      head,
      userMsg,
      {
        kind: 'artifact',
        id: 'art-img',
        objectKey: '',
        digest: 'd'.repeat(64),
        filename: 'vision-crop-1.png',
        mime: 'image/png',
        size: 2048,
        fileId: 'f-1',
      },
      finalMsg,
    ];
    render(<MessageList items={items} />);
    // 收起态（无 turn-block）：产物卡仍在流内
    expect(screen.queryByTestId('turn-block')).toBeNull();
    expect(screen.getByTestId('artifact-card')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
    });
    expect(screen.getByText('已生成图片')).toBeInTheDocument();
  });

  it('完成轮收起态：screenshot 工具行恒显（tool-card-shot 图直接可见），非图产物也恒显（item 282 A-4）', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
      }),
    );
    const shot: UiItem = {
      kind: 'tool',
      id: 't-shot',
      callId: 't-shot',
      tool: 'screenshot',
      status: 'ok',
      summary: '',
      response: { mimeType: 'image/png', width: 8, height: 8, base64: 'A'.repeat(200) },
    };
    const md: UiItem = {
      kind: 'artifact',
      id: 'art-md',
      objectKey: '',
      digest: 'd'.repeat(64),
      filename: 'report.md',
      mime: 'text/markdown',
      size: 300,
      fileId: 'f-2',
    };
    render(<MessageList items={[head, userMsg, shot, md, finalMsg]} />);
    expect(screen.queryByTestId('turn-block')).toBeNull();
    // 带图工具卡保留（shot 图不进展开体，常显）
    expect(screen.getByTestId('tool-card-shot')).toBeInTheDocument();
    // 非图产物卡也恒显（A-4：任意 mime 产物不随工作过程折叠）；单产物不挂产物条
    expect(screen.getByTestId('artifact-card')).toBeInTheDocument();
    expect(screen.queryByTestId('turn-artifacts-bar')).toBeNull();
    // 状态头仍可折叠（历史非空）
    expect(screen.getByRole('button', { name: '展开本轮工作过程' })).toBeInTheDocument();
  });
});

// ---- item 282 A-4：turn 产物条（≥2 产物聚合索引；单产物不挂；live/replay 同源） ----
describe('MessageList 轮次产物条（item 282 A-4）', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });
  const stubFetch = () =>
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
      }),
    );
  const userMsg: UiItem = { kind: 'message', id: 'u1', role: 'user', text: '生成两份产物' };
  const finalMsg: UiItem = {
    kind: 'message',
    id: 'a1',
    role: 'assistant',
    text: '已生成两份产物',
  };
  const head: UiItem = { kind: 'turn_head', id: 'th1', state: 'done', durationMs: 12_000 };
  const imgA: UiItem = {
    kind: 'artifact',
    id: 'art-img',
    objectKey: '',
    digest: 'd'.repeat(64),
    filename: 'shot.png',
    mime: 'image/png',
    size: 2048,
    fileId: 'f-img',
  };
  const mdA: UiItem = {
    kind: 'artifact',
    id: 'art-md',
    objectKey: '',
    digest: 'd'.repeat(64),
    filename: 'report.md',
    mime: 'text/markdown',
    size: 300,
    fileId: 'f-md',
  };

  it('≥2 产物完成轮收起态：行内产物卡恒显 + 产物条聚合（缩略图 + compact 卡）；单产物不挂条', async () => {
    stubFetch();
    const { unmount } = render(<MessageList items={[head, userMsg, imgA, mdA, finalMsg]} />);
    // 收起态无整体块；行内两张产物卡照旧恒显（P1）
    expect(screen.queryByTestId('turn-block')).toBeNull();
    expect(screen.getAllByTestId('artifact-card')).toHaveLength(2);
    // 产物条（聚合索引）
    const bar = screen.getByTestId('turn-artifacts-bar');
    expect(bar).toHaveAttribute('data-count', '2');
    expect(screen.getByTestId('turn-artifacts-label')).toHaveTextContent('本轮产物 · 2');
    await waitFor(() => {
      expect(screen.getByTestId('turn-artifacts-thumb')).toBeInTheDocument();
    });
    // 非图产物 → compact 卡（图标+文件名+下载），图片 → 缩略图（不复用全卡）
    expect(screen.getByTestId('artifact-compact')).toHaveTextContent('report.md');
    expect(bar.querySelectorAll('[data-testid="artifact-card"]')).toHaveLength(0);
    expect(bar.querySelectorAll('[data-testid="artifact-compact"]')).toHaveLength(1);
    await waitFor(() => {
      expect(screen.getByTestId('artifact-compact-download')).toHaveAttribute(
        'download',
        'report.md',
      );
    });
    unmount();
    // 单产物 turn 不挂条（行内卡已恒显，避免重复）
    stubFetch();
    render(<MessageList items={[head, userMsg, imgA, finalMsg]} />);
    expect(screen.queryByTestId('turn-artifacts-bar')).toBeNull();
    expect(screen.getByTestId('artifact-card')).toBeInTheDocument();
  });

  it('展开/收起无重复：行内产物卡各一张、产物条唯一且不进整体块', () => {
    stubFetch();
    render(<MessageList items={[head, userMsg, imgA, mdA, finalMsg]} />);
    expect(screen.getAllByTestId('artifact-card')).toHaveLength(2);
    expect(screen.getAllByTestId('turn-artifacts-bar')).toHaveLength(1);
    // 展开：行内卡收进整体块（块外不重复）；产物条留在轮次末尾块外
    fireEvent.click(screen.getByRole('button', { name: '展开本轮工作过程' }));
    const block = screen.getByTestId('turn-block');
    expect(block.querySelectorAll('[data-testid="artifact-card"]')).toHaveLength(2);
    expect(screen.getAllByTestId('artifact-card')).toHaveLength(2);
    expect(screen.getAllByTestId('turn-artifacts-bar')).toHaveLength(1);
    expect(
      screen.getByTestId('turn-artifacts-bar').closest('[data-testid="turn-block"]'),
    ).toBeNull();
    // 收起：回到恒显行内卡；产物条唯一
    fireEvent.click(screen.getByRole('button', { name: '收起本轮工作过程' }));
    expect(screen.queryByTestId('turn-block')).toBeNull();
    expect(screen.getAllByTestId('artifact-card')).toHaveLength(2);
    expect(screen.getAllByTestId('turn-artifacts-bar')).toHaveLength(1);
  });

  it('点击产物条缩略图开共享 ImageLightbox（ESC 关闭 + 下载钮）', async () => {
    stubFetch();
    render(<MessageList items={[head, userMsg, imgA, mdA, finalMsg]} />);
    await waitFor(() => {
      expect(screen.getByTestId('turn-artifacts-thumb')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('turn-artifacts-lightbox')).toBeNull();
    fireEvent.click(screen.getByTestId('turn-artifacts-thumb'));
    const lightbox = screen.getByTestId('turn-artifacts-lightbox');
    const big = lightbox.querySelector('img');
    expect(big).toHaveAttribute('alt', 'shot.png');
    expect(big?.className).toContain('max-h-[85vh]');
    expect(big?.className).toContain('max-w-[85vw]');
    expect(screen.getByTestId('lightbox-download')).toHaveAttribute('download', 'shot.png');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('turn-artifacts-lightbox')).toBeNull();
  });

  it('产物条随轮次末尾落位（最终正文之后），运行中轮次也出条', async () => {
    stubFetch();
    const runningHead: UiItem = { kind: 'turn_head', id: 'th-run', state: 'running' };
    render(
      <MessageList
        items={[runningHead, userMsg, imgA, mdA, finalMsg]}
        running
        runningSince={Date.now()}
      />,
    );
    const bar = screen.getByTestId('turn-artifacts-bar');
    const finalText = screen.getByText('已生成两份产物');
    // 产物条在最终正文之后（DOM 顺序）
    expect(finalText.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.getByTestId('turn-working')).toBeInTheDocument();
  });
});
