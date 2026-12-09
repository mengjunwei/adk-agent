// 子会话分屏面板实时增流测试（F2）：events/stream 订阅挂载 + 工具事件增量
// upsert（started 建运行卡 / finished 终态回填）+ 窗口期缓冲 flush（订阅先于
// 装载的时序裁决）+ 非工具变体过滤 + 同 callId 防双卡。断言纪律与既有组件
// 测试一致：中文文案、testid 寻址、中文注释。
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterAll, beforeAll, afterEach, describe, expect, it, vi } from 'vitest';
import { SubagentSessionPanel } from '@/components/SubagentSessionPanel';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { SubagentSnapshot, SseEvent } from '@/api/types';

// jsdom 无布局引擎：MessageList 虚拟化 stub（SubagentSessionPanel.test 同款手法）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  HTMLElement.prototype.scrollTo = () => {};
});

afterEach(cleanup);
afterAll(() => {
  vi.restoreAllMocks();
});

/** 快照夹具（SubagentSessionPanel.test 同款）。 */
function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'running',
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

/** 快照装载夹具（回放面：user 提问 + 已完成工具卡 c-1 + 报告全文）。 */
const CHILD_EVENTS = {
  items: [
    { ordinal: 1, kind: 'message', role: 1, text: '调查依赖问题', meta: null, createdAt: '2026-12-08T00:00:00Z' },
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
    { ordinal: 4, kind: 'message', role: 2, text: '根因是版本冲突，已修复并复测通过。', meta: null, createdAt: '2026-12-08T00:00:10Z' },
  ],
  nextCursor: null,
};

/** 增流 mock client：httpFetch 承载快照装载（可挂起），sseFetch 承载长驻订阅
 * （emit 手工注入帧——decodeSse 之后的 typed 事件形态）。 */
function makeStreamingClient(opts?: {
  events?: unknown;
  /** 装载 GET 挂起（窗口期缓冲测试用——resolve 后放行） */
  holdEvents?: boolean;
}) {
  const paths: string[] = [];
  let onEvent: ((ev: SseEvent) => void) | null = null;
  let resolveStream: (() => void) | null = null;
  let resolveEvents: (() => void) | null = null;
  const client = {
    httpFetch: vi.fn(async (path: string) => {
      paths.push(path);
      if (path.includes('/events?')) {
        if (opts?.holdEvents) {
          await new Promise<void>((resolve) => {
            resolveEvents = resolve;
          });
        }
        return opts?.events ?? CHILD_EVENTS;
      }
      return null;
    }),
    sseFetch: vi.fn(async (path: string, o: { onEvent: (ev: SseEvent) => void }) => {
      paths.push(path);
      onEvent = o.onEvent;
      await new Promise<void>((resolve) => {
        resolveStream = resolve;
      });
    }),
  } as unknown as ApiClient;
  return {
    client,
    paths,
    /** 注入一帧（typed SseEvent——订阅通道的 decode 后形态） */
    emit: (ev: SseEvent) => onEvent?.(ev),
    /** 结束长驻流（测试收尾防悬挂 Promise） */
    endStream: () => resolveStream?.(),
    /** 放行挂起的装载 GET */
    releaseEvents: () => resolveEvents?.(),
  };
}

function renderPanel(client: ApiClient, snapshot: SubagentSnapshot | null) {
  return render(
    <ApiClientProvider client={client}>
      <SubagentSessionPanel childSessionId="subagent-01a2-31a8" snapshot={snapshot} onClose={() => {}} />
    </ApiClientProvider>,
  );
}

describe('SubagentSessionPanel 增流（F2）', () => {
  it('subscribes_events_stream：面板打开即挂子会话频道订阅（剥前缀寻址）', async () => {
    const rig = makeStreamingClient();
    renderPanel(rig.client, snap({}));
    await waitFor(() => expect(rig.paths.some((p) => p.includes('/events/stream'))).toBe(true));
    expect(rig.paths.find((p) => p.includes('/events/stream'))).toBe(
      '/api/sessions/01a2-31a8/events/stream',
    );
    rig.endStream();
  });

  it('live_upserts_tool_cards：装载完成后注入 started/finished——运行卡建卡与终态回填', async () => {
    const rig = makeStreamingClient();
    const { container } = renderPanel(rig.client, snap({}));
    // 快照装载终态（回放卡 + 报告全文就位）
    await waitFor(() => expect(screen.getByText('根因是版本冲突，已修复并复测通过。')).toBeInTheDocument());
    const before = screen.getAllByTestId('tool-card').length;
    // 注入增量：started（建运行卡——data-status=running）→ finished（终态回填 ok）
    rig.emit({ type: 'tool_call_started', callId: 'c-live-1', tool: 'shell' });
    await waitFor(() => expect(screen.getAllByTestId('tool-card').length).toBe(before + 1));
    const runningCard = container.querySelector('[data-testid="tool-card"][data-status="running"]');
    expect(runningCard).not.toBeNull();
    rig.emit({
      type: 'tool_call_finished',
      callId: 'c-live-1',
      tool: 'shell',
      isError: false,
      summary: 'exit 0',
      response: { output: 'done' },
    });
    await waitFor(() =>
      expect(
        container.querySelector('[data-testid="tool-card"][data-status="running"]'),
      ).toBeNull(),
    );
    // finished 不再新增卡（started 卡原位回填终态 ok——summary 在折叠输出块内，
    // 可见面断言走 data-status）
    expect(screen.getAllByTestId('tool-card').length).toBe(before + 1);
    expect(
      container.querySelectorAll('[data-testid="tool-card"][data-status="ok"]').length,
    ).toBe(before + 1);
    rig.endStream();
  });

  it('buffers_events_before_hydration：订阅先于装载的窗口期事件缓冲 flush（零丢失）', async () => {
    const rig = makeStreamingClient({ holdEvents: true });
    renderPanel(rig.client, snap({}));
    // 订阅已挂、装载 GET 挂起——窗口期注入事件（应缓冲不丢）
    await waitFor(() => expect(rig.paths.some((p) => p.includes('/events/stream'))).toBe(true));
    rig.emit({ type: 'tool_call_started', callId: 'c-win', tool: 'shell' });
    rig.emit({
      type: 'tool_call_finished',
      callId: 'c-win',
      tool: 'shell',
      isError: false,
      summary: 'windowed',
      response: null,
    });
    // 放行装载——快照与缓冲合并渲染（回放卡 1 + 缓冲卡 1）
    rig.releaseEvents();
    await waitFor(() => expect(screen.getByText('根因是版本冲突，已修复并复测通过。')).toBeInTheDocument());
    await waitFor(() => expect(screen.getAllByTestId('tool-card').length).toBe(2));
    rig.endStream();
  });

  it('filters_non_tool_variants：文本/快照类变体不进面板（只取工具链）', async () => {
    const rig = makeStreamingClient();
    renderPanel(rig.client, snap({}));
    await waitFor(() => expect(screen.getByText('根因是版本冲突，已修复并复测通过。')).toBeInTheDocument());
    const before = screen.getAllByTestId('tool-card').length;
    rig.emit({ type: 'text_delta', delta: '面板不该显示的正文' });
    rig.emit({
      type: 'subagent_running',
      subagent: snap({ status: 'running', toolCount: BigInt(3), currentTool: 'shell' }),
    });
    rig.emit({ type: 'thinking_delta', delta: '思考增量' });
    // 观察窗内零新卡 + 注入的文本不出现（变体过滤面）
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.getAllByTestId('tool-card').length).toBe(before);
    expect(screen.queryByText('面板不该显示的正文')).not.toBeInTheDocument();
    rig.endStream();
  });

  it('no_duplicate_card_for_existing_call：started 同 callId 已在快照——不双卡，finished 原卡回填', async () => {
    const rig = makeStreamingClient();
    renderPanel(rig.client, snap({}));
    await waitFor(() => expect(screen.getAllByTestId('tool-card').length).toBeGreaterThan(0));
    const before = screen.getAllByTestId('tool-card').length;
    // 快照已有 c-1（tool_result 行派生终态卡）——started 重派不双卡
    rig.emit({ type: 'tool_call_started', callId: 'c-1', tool: 'shell' });
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.getAllByTestId('tool-card').length).toBe(before);
    // finished 原卡回填（resume 重派场景——数量不变，仍为终态 ok 卡）
    rig.emit({
      type: 'tool_call_finished',
      callId: 'c-1',
      tool: 'shell',
      isError: false,
      summary: 're-run done',
      response: { output: 'again' },
    });
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.getAllByTestId('tool-card').length).toBe(before);
    rig.endStream();
  });
});
