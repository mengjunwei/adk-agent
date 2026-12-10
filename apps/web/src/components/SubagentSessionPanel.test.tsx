// 子会话分屏面板测试（分屏交互批）：头部（名称/七态徽标/关闭钮）+ 子会话事件
// 装载渲染（剥前缀寻址 + replayToItems 同管线派生——消息/工具卡同形态）+ 失败
// 横幅 + 关闭回调。断言纪律与既有组件测试一致：中文文案、testid 寻址、中文注释。
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeAll, afterEach, describe, expect, it, vi } from 'vitest';
import { SubagentSessionPanel } from '@/components/SubagentSessionPanel';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { SubagentSnapshot } from '@/api/types';

// jsdom 无布局引擎：MessageList 虚拟化首测会把视口裁成 0 高 → 无可见虚拟行。
// stub 出非零视口（ChatPage.test 同款手法；仅本文件生效）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

afterEach(cleanup);

/** 子会话事件夹具（envelope data 面——httpFetch 解包后形态）：user 提问 +
 * assistant 报告全文 + 业务行工具调用/结果（replayToItems 双形态解析的业务侧）。 */
const CHILD_EVENTS = {
  items: [
    {
      ordinal: 1,
      kind: 'message',
      role: 1,
      text: '调查依赖问题',
      meta: null,
      createdAt: '2026-12-08T00:00:00Z',
    },
    {
      ordinal: 2,
      kind: 'tool_call',
      role: 4,
      text: 'shell',
      meta: { callId: 'c-1', args: '"cargo tree"' },
      createdAt: '2026-12-08T00:00:05Z',
    },
    {
      ordinal: 3,
      kind: 'tool_result',
      role: 4,
      text: 'shell',
      meta: { callId: 'c-1', response: { output: 'ok' }, isError: false },
      createdAt: '2026-12-08T00:00:06Z',
    },
    {
      ordinal: 4,
      kind: 'message',
      role: 2,
      text: '根因是版本冲突，已修复并复测通过。',
      meta: null,
      createdAt: '2026-12-08T00:00:10Z',
    },
  ],
  nextCursor: null,
};

/** 快照夹具（wire v4 同款口径——subagentStatus 单源）。 */
function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'completed',
    mode: 'fresh',
    sessionId: 'subagent-01a2-31a8',
    parentSessionId: 'p-1',
    depth: 1,
    runs: 1,
    task: '调查依赖问题',
    resultPreview: null,
    errorPreview: null,
    toolCount: null,
    currentTool: null,
    diffStats: null,
    notifyParent: true,
    createdAt: '2026-12-08T00:00:00Z',
    updatedAt: '2026-12-08T00:00:00Z',
    ...overrides,
  };
}

/** mock client：events 按路径返回（或抛错）。 */
function makeClient(opts?: { events?: unknown; failEvents?: boolean }) {
  const paths: string[] = [];
  const client = {
    httpFetch: vi.fn(async (path: string) => {
      paths.push(path);
      if (path.includes('/events')) {
        if (opts?.failEvents) throw new Error('net down');
        return opts?.events ?? CHILD_EVENTS;
      }
      return null;
    }),
  } as unknown as ApiClient;
  return { client, paths };
}

function renderPanel(client: ApiClient, snapshot: SubagentSnapshot | null, onClose = () => {}) {
  return render(
    <ApiClientProvider client={client}>
      <SubagentSessionPanel
        childSessionId="subagent-01a2-31a8"
        snapshot={snapshot}
        onClose={onClose}
      />
    </ApiClientProvider>,
  );
}

describe('SubagentSessionPanel', () => {
  it('renders_head：头部渲染状态图标+名称+七态徽标+关闭钮（快照驱动）', () => {
    const { client } = makeClient({ events: { items: [], nextCursor: null } });
    renderPanel(client, snap({ status: 'running' }));
    expect(screen.getByTestId('subagent-panel')).toBeInTheDocument();
    // 状态图标语义（subagentStatus 单源导出）：running=loader 旋转环
    expect(screen.getByTestId('subagent-status-icon')).toHaveAttribute('data-glyph', 'loader');
    expect(screen.getByTestId('subagent-panel-name')).toHaveTextContent('调查员');
    expect(screen.getByTestId('subagent-panel-status')).toHaveTextContent('运行中');
    expect(screen.getByRole('button', { name: '关闭子会话面板' })).toBeInTheDocument();
  });

  it('head_fallback_without_snapshot：刷新态快照未装载时头部兜底名（剥前缀 id）+ 徽标兜灰', () => {
    const { client } = makeClient({ events: { items: [], nextCursor: null } });
    renderPanel(client, null);
    expect(screen.getByTestId('subagent-panel-name')).toHaveTextContent('01a2-31a8');
    expect(screen.getByTestId('subagent-panel-status')).toHaveTextContent('unknown');
  });

  it('fetches_stripped_uuid：请求剥 subagent- 前缀寻址（带前缀 404 实证规避）', async () => {
    const { client, paths } = makeClient({ events: { items: [], nextCursor: null } });
    renderPanel(client, snap({}));
    await waitFor(() => expect(paths.some((p) => p.includes('/events'))).toBe(true));
    expect(paths.find((p) => p.includes('/events'))).toBe(
      '/api/sessions/01a2-31a8/events?cursor=&limit=200',
    );
  });

  it('renders_child_stream：子会话事件经 replayToItems 派生——消息+工具卡+报告全文同形态', async () => {
    const { client } = makeClient({});
    renderPanel(client, snap({}));
    // user 任务气泡 + 状态头 + assistant 报告全文（轮次模型——对齐参照实现：
    // 子会话事件无 run 起止行，派生层按用户输入补隐式轮次头；完成轮次默认
    // 只留「气泡 → 状态头 → 最新正文」，工具卡折进历史）
    await waitFor(() => expect(screen.getByText('调查依赖问题')).toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByText('根因是版本冲突，已修复并复测通过。')).toBeInTheDocument(),
    );
    expect(screen.getByTestId('turn-head')).toBeInTheDocument();
    expect(screen.queryByTestId('tool-card')).not.toBeInTheDocument();
    // 点状态头展开折叠历史 → 工具卡（业务行派生）落位
    fireEvent.click(screen.getByTestId('turn-head').querySelector('button') as HTMLElement);
    expect(await screen.findByTestId('tool-card')).toBeInTheDocument();
    // 骨架屏已收（装载终态）
    expect(screen.queryByTestId('message-list-skeleton')).not.toBeInTheDocument();
  });

  it('crashed_run_tail_closes_running_turn_head：尾部悬挂 running 轮次头收尾为已停止（Q4）', async () => {
    // 崩溃轮回放形态：run_started 之后无终态行（run_finished/interrupted 缺席）
    // ——快照装载下不可能有在途轮，running 头是悬挂态
    const { client } = makeClient({
      events: {
        items: [
          {
            ordinal: 1,
            kind: 'run_started',
            role: 3,
            text: null,
            meta: { runId: 'r-9' },
            createdAt: '2026-12-08T00:00:00Z',
          },
          {
            ordinal: 2,
            kind: 'message',
            role: 1,
            text: '中断前的任务',
            meta: null,
            createdAt: '2026-12-08T00:00:01Z',
          },
        ],
        nextCursor: null,
      },
    });
    renderPanel(client, snap({ status: 'failed' }));
    await waitFor(() => expect(screen.getByText('中断前的任务')).toBeInTheDocument());
    // 尾部 running 轮次头落 interrupted（已停止）——不呈"工作中"假活动
    expect(screen.getByText('已停止')).toBeInTheDocument();
    expect(screen.queryByText('工作中')).not.toBeInTheDocument();
  });

  it('running_snapshot_keeps_running：运行中打开面板（R2-I2）——快照 running 时不误标已停止', async () => {
    // F2 核心场景：子代理运行中打开分屏面板——回放尾部 run_started 无终态行
    // （run 仍在途），流尾工作状态行保持「工作中」；面板头同样显示"运行中"——同屏一致
    // （快照即事实源：在途轮是真实活动，不是 Q4 的悬挂态）
    const { client } = makeClient({
      events: {
        items: [
          {
            ordinal: 1,
            kind: 'run_started',
            role: 3,
            text: null,
            meta: { runId: 'r-9' },
            createdAt: '2026-12-08T00:00:00Z',
          },
          {
            ordinal: 2,
            kind: 'message',
            role: 1,
            text: '在途任务',
            meta: null,
            createdAt: '2026-12-08T00:00:01Z',
          },
        ],
        nextCursor: null,
      },
    });
    renderPanel(client, snap({ status: 'running' }));
    await waitFor(() => expect(screen.getByText('在途任务')).toBeInTheDocument());
    // 运行中不出状态头——流尾工作状态行「工作中 N…」承载在途态（不被收尾误标"已停止"）
    expect(screen.queryByTestId('turn-head')).toBeNull();
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent('工作中');
    expect(screen.getByTestId('turn-working-elapsed')).toHaveTextContent(/.+秒|.+时|.+分/);
    expect(screen.queryByText('已停止')).not.toBeInTheDocument();
    // 面板头与轮次头同屏一致（运行中）
    expect(screen.getByTestId('subagent-panel-status')).toHaveTextContent('运行中');
  });

  it('running_to_terminal_converges_turn_head：快照 running→failed 后状态行收起、轮次头收敛已停止（收尾派生响应快照态）', async () => {
    // 子会话频道只转发工具事件（无 run_finished 帧）——头部收敛依赖收尾派生
    // 挂快照状态：父频道 SSE 推终态快照（props.snapshot 更新）即重算收尾
    const { client } = makeClient({
      events: {
        items: [
          {
            ordinal: 1,
            kind: 'run_started',
            role: 3,
            text: null,
            meta: { runId: 'r-9' },
            createdAt: '2026-12-08T00:00:00Z',
          },
          {
            ordinal: 2,
            kind: 'message',
            role: 1,
            text: '在途任务',
            meta: null,
            createdAt: '2026-12-08T00:00:01Z',
          },
        ],
        nextCursor: null,
      },
    });
    const view = renderPanel(client, snap({ status: 'running' }));
    await waitFor(() => expect(screen.getByTestId('turn-working')).toBeInTheDocument());
    expect(screen.queryByText('已停止')).not.toBeInTheDocument();
    // 终态快照到达（failed）：流尾状态行收起 + 轮次头收敛"已停止"，无需重开面板/重拉事件
    view.rerender(
      <ApiClientProvider client={client}>
        <SubagentSessionPanel
          childSessionId="subagent-01a2-31a8"
          snapshot={snap({ status: 'failed' })}
          onClose={() => {}}
        />
      </ApiClientProvider>,
    );
    await waitFor(() => expect(screen.getByText('已停止')).toBeInTheDocument());
    expect(screen.queryByTestId('turn-working')).not.toBeInTheDocument();
  });

  it('shows_skeleton_while_loading：装载期渲染骨架屏', () => {
    // 永不回包的 client：骨架屏持续（异步断言只在 resolve 后收敛）
    const client = {
      httpFetch: vi.fn(() => new Promise(() => {})),
    } as unknown as ApiClient;
    renderPanel(client, snap({}));
    expect(screen.getByTestId('message-list-skeleton')).toBeInTheDocument();
  });

  it('shows_error_banner_on_failure：装载失败渲染错误横幅（面板内失败，不炸宿主页）', async () => {
    const { client } = makeClient({ failEvents: true });
    renderPanel(client, snap({}));
    await waitFor(() =>
      expect(screen.getByText('会话历史装载失败，请稍后重试')).toBeInTheDocument(),
    );
  });

  it('close_button_fires_onClose：关闭钮触发宿主回调（撤 ?child= 回单栏）', () => {
    const { client } = makeClient({ events: { items: [], nextCursor: null } });
    const onClose = vi.fn();
    renderPanel(client, snap({}), onClose);
    fireEvent.click(screen.getByTestId('subagent-panel-close'));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('renders_tab_shaped_head：头部标签页形态（规格 4）——tab 块承载图标/名称/状态/关闭钮', () => {
    // 形态重构批：面板头改标签页形态（上圆角 tab 块 + × 关闭——参照规格 4
    // 「分栏顶部标签页：子代理名 + × 关闭」）；全部头部元素收进 tab 块
    const { client } = makeClient({ events: { items: [], nextCursor: null } });
    renderPanel(client, snap({ status: 'running' }));
    const tab = screen.getByTestId('subagent-panel-tab');
    expect(tab).toBeInTheDocument();
    // 名称/状态/关闭钮都在 tab 块内（within 限定——面板域单挂载场景）
    expect(tab).toHaveTextContent('调查员');
    expect(tab).toHaveTextContent('运行中');
    expect(tab.contains(screen.getByTestId('subagent-panel-close'))).toBe(true);
  });

  it('working_row_running_tick_and_terminal_absent：运行中流尾工作状态行实时计时，终态/快照缺席不挂载', async () => {
    // 对齐参照实现：在途状态不落面板底部固定条，而是消息流末尾的 loading slot 行
    // 「工作中 N…」（起算点 = 子代理快照 createdAt）；终态与快照缺席零噪音
    const { client } = makeClient({ events: { items: [], nextCursor: null } });
    const view = renderPanel(client, snap({ status: 'running' }));
    // 事件装载完成后状态行落流尾（装载期走骨架屏）
    expect(await screen.findByTestId('turn-working')).toBeInTheDocument();
    expect(screen.getByTestId('turn-working-label')).toHaveTextContent('工作中');
    expect(screen.getByTestId('turn-working-elapsed')).toHaveTextContent(/.+秒|.+时|.+分/);
    // 旧底部固定状态条撤除
    expect(screen.queryByTestId('subagent-panel-statusbar')).not.toBeInTheDocument();
    // 终态（completed）：状态行撤除（渲染层派生随快照态收敛）
    view.rerender(
      <ApiClientProvider client={client}>
        <SubagentSessionPanel
          childSessionId="subagent-01a2-31a8"
          snapshot={snap({ status: 'completed' })}
          onClose={() => {}}
        />
      </ApiClientProvider>,
    );
    expect(screen.queryByTestId('turn-working')).not.toBeInTheDocument();
    // 快照缺席（刷新态回读未完成）：同样不挂载
    view.rerender(
      <ApiClientProvider client={client}>
        <SubagentSessionPanel
          childSessionId="subagent-01a2-31a8"
          snapshot={null}
          onClose={() => {}}
        />
      </ApiClientProvider>,
    );
    expect(screen.queryByTestId('turn-working')).not.toBeInTheDocument();
  });
});
