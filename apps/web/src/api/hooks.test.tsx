// useRunStream / useChatState 装配测试：假 ApiClient 直接驱动 SSE 回调。
import { act, render, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatProvider, useChatDispatch, useChatState } from '@/state/chat';
import { useRunRestore, useRunStream, useSession, useSubagentEvents, useSubagentSnapshots } from '@/api/hooks';
import { ApiClient } from '@/api/client';

/** 直接驱动 SSE 回调的假 ApiClient：记录请求（含 signal）并回调 onEvent。 */
function makeClient(
  events: (emit: (type: string, payload?: Record<string, unknown>) => void) => void,
): {
  client: ApiClient;
  calls: Array<{ path: string; json: unknown; signal?: AbortSignal }>;
} {
  const calls: Array<{ path: string; json: unknown; signal?: AbortSignal }> = [];
  const client = {
    // 偏差修正：brief 原稿 httpFetch 不记录 calls，cancel 测试断言必然失败，此处补记录
    httpFetch: vi.fn((path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      return Promise.resolve(undefined);
    }),
    sseFetch: vi.fn(
      (
        path: string,
        opts: { json: unknown; signal?: AbortSignal; onEvent: (e: unknown) => void },
      ) => {
        calls.push({ path, json: opts.json, signal: opts.signal });
        // 偏差修正：brief 原稿 makeClient 签名与用法矛盾（events 收到发射器而非直接发射），
        // 此处把 emit 发射器交给 setup 回调，emit(type, payload) 即注入一条 SSE 事件
        events((type, payload) => opts.onEvent({ type, ...payload }));
        return Promise.resolve();
      },
    ),
  } as unknown as ApiClient;
  return { client, calls };
}

function Harness(props: {
  client: ApiClient;
  onReady: (api: ReturnType<typeof useRunStream>) => void;
}) {
  const dispatch = useChatDispatch();
  const state = useChatState();
  const run = useRunStream(props.client, 's-1');
  props.onReady(run);
  return (
    <div>
      <span data-testid="items">{JSON.stringify(state.items)}</span>
      <button onClick={() => dispatch({ type: 'noop' })}>tick</button>
    </div>
  );
}

/** sessionId 可变装配（会话切换串台根修测试）：rerender 变更 sessionId 模拟
 * /sessions/:id 路由参数切换——同一 ChatPage 实例复用、组件不卸载。 */
function SwitchHarness(props: {
  client: ApiClient;
  sessionId: string;
  onReady: (api: ReturnType<typeof useRunStream>) => void;
}) {
  const dispatch = useChatDispatch();
  const state = useChatState();
  const run = useRunStream(props.client, props.sessionId);
  props.onReady(run);
  return (
    <div>
      <span data-testid="running">{String(state.running)}</span>
      <span data-testid="items">{JSON.stringify(state.items)}</span>
      <button onClick={() => dispatch({ type: 'noop' })}>tick</button>
    </div>
  );
}

describe('useRunStream', () => {
  it('text_delta 经合帧后作为单次聚合 delta 派发到 store', async () => {
    const { client, calls } = makeClient((emit) => {
      // 注入两段增量：经 rAF 合帧应在单帧内聚合后派发（本用例断言请求体形态）
      emit('text_delta', { delta: '你' });
      emit('text_delta', { delta: '好' });
    });
    const ready = vi.fn();
    render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('你好');
      // 等一帧让 rAF 合帧 flush 在 act 内完成，避免帧回调在 act 外触发 dispatch
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(calls[0]?.path).toBe('/api/sessions/s-1/run'));
    expect(calls[0]?.json).toEqual({ messages: [{ role: 'user', text: '你好' }] });
  });

  it('同一帧内思考尾巴与正文开头同包到达：按到达顺序派发——正文不被劈成「正文头 / 思考行 / 正文尾」', async () => {
    // 真实 SSE 抓包形态（思考 → 正文切换处）：思考的最后几截与正文头两个字在
    // 同一个网络包到达。此前缓冲分桶合并、固定「先正文后思考」派发，reducer
    // 收到的是「我先 → 思考尾巴 → 一下…」，一句话被劈成三行（用户实测根因）
    let laterEmit: ((type: string, payload?: Record<string, unknown>) => void) | null = null;
    const { client } = makeClient((emit) => {
      emit('thinking_delta', { delta: '先确认' });
      emit('thinking_delta', { delta: '工作区' });
      emit('text_delta', { delta: '我先' });
      emit('text_delta', { delta: '快速' });
      laterEmit = emit;
    });
    const ready = vi.fn();
    const { container } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('调研一下');
      await new Promise((resolve) => requestAnimationFrame(resolve));
      // 下一帧：正文继续到达
      laterEmit?.('text_delta', { delta: '看一下' });
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(container.textContent).toContain('看一下'));
    const items = JSON.parse(
      container.querySelector('[data-testid="items"]')?.textContent ?? '[]',
    ) as Array<{ kind: string; role?: string; text?: string; streaming?: boolean }>;
    // items[0] 为 optimistic_user 的提示词消息
    expect(items[0]).toMatchObject({ kind: 'message', role: 'user', text: '调研一下' });
    // 思考一行（全文完整，已落定）+ 正文一行（整句连续，仍在流式）
    expect(items.slice(1)).toMatchObject([
      { kind: 'reasoning', text: '先确认工作区', streaming: false },
      { kind: 'message', role: 'assistant', text: '我先快速看一下', streaming: true },
    ]);
  });

  it('同一帧内正文之后才开始的新思考块：仍是独立一行（保序派发不改变块语义）', async () => {
    const { client } = makeClient((emit) => {
      emit('text_delta', { delta: '第一段' });
      emit('thinking_delta', { delta: '新思考' });
      emit('text_delta', { delta: '第二段' });
    });
    const ready = vi.fn();
    const { container } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('hi');
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(container.textContent).toContain('第二段'));
    const items = JSON.parse(
      container.querySelector('[data-testid="items"]')?.textContent ?? '[]',
    ) as Array<{ kind: string; role?: string; text?: string }>;
    expect(items.slice(1)).toMatchObject([
      { kind: 'message', role: 'assistant', text: '第一段' },
      { kind: 'reasoning', text: '新思考' },
      { kind: 'message', role: 'assistant', text: '第二段' },
    ]);
  });

  it('start 携带附件：请求体 attachments 为 UploadAck.id 列表，optimistic 气泡落元数据', async () => {
    const { client, calls } = makeClient(() => undefined);
    const ready = vi.fn();
    const { container } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('看图', [
        { id: 'u-1', name: '截图.png', mime: 'image/png', size: 12, kind: 1, url: 'blob:m' },
      ]);
    });
    await waitFor(() => expect(calls[0]?.path).toBe('/api/sessions/s-1/run'));
    expect(calls[0]?.json).toEqual({
      messages: [{ role: 'user', text: '看图' }],
      attachments: ['u-1'],
    });
    const items = JSON.parse(
      container.querySelector('[data-testid="items"]')?.textContent ?? '[]',
    ) as Array<{ kind: string; attachments?: Array<{ id: string }> }>;
    expect(items[0]?.attachments?.[0]?.id).toBe('u-1');
  });

  it('非增量事件打断合帧后，后续 delta 仍会被重新调度合帧（stale cancel 修复）', async () => {
    const { client } = makeClient((emit) => {
      emit('text_delta', { delta: '前' });
      emit('tool_call_started', { callId: 'c-1', tool: 'shell' });
      emit('text_delta', { delta: '后' });
    });
    const ready = vi.fn();
    const { container } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('hi');
      // 等两帧：第一条 delta 的合帧帧被打断后重排，第二条 delta 需新的帧完成 flush
      await new Promise((resolve) => requestAnimationFrame(resolve));
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(container.textContent).toContain('后'));
    const items = JSON.parse(
      container.querySelector('[data-testid="items"]')?.textContent ?? '[]',
    ) as Array<{ kind: string; text?: string; tool?: string }>;
    // items[0] 为 optimistic_user 的提示词消息，delta 消息从 items[1] 起
    expect(items[0]).toMatchObject({ kind: 'message', role: 'user', text: 'hi' });
    expect(items[1]).toMatchObject({ kind: 'message', text: '前' });
    expect(items[2]).toMatchObject({ kind: 'tool', tool: 'shell' });
    expect(items[3]).toMatchObject({ kind: 'message', text: '后' });
  });

  it('流异常中断后，新 run 的消息不拼接上一 run 残留增量', async () => {
    const paths: string[] = [];
    const client = {
      httpFetch: vi.fn(() => Promise.resolve(undefined)),
      sseFetch: vi.fn((path: string, opts: { onEvent: (e: unknown) => void }) => {
        paths.push(path);
        if (paths.length === 1) {
          // 第一次 run：发出一条 delta 后流异常中断（残留滞留 buffer）
          opts.onEvent({ type: 'text_delta', delta: '残留' });
          return Promise.reject(new Error('stream broken'));
        }
        opts.onEvent({ type: 'text_delta', delta: '新' });
        return Promise.resolve();
      }),
    } as unknown as ApiClient;
    const ready = vi.fn();
    const { container } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await expect(run?.start('q1')).rejects.toThrow('stream broken');
      await run?.start('q2');
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() => expect(container.textContent).toContain('新'));
    const text = container.textContent ?? '';
    expect(text).not.toContain('残留');
  });

  it('卸载时中断在途流（abort 生效）并取消挂起帧', async () => {
    const signals: Array<AbortSignal | undefined> = [];
    const client = {
      httpFetch: vi.fn(() => Promise.resolve(undefined)),
      sseFetch: vi.fn((_path: string, opts: { signal?: AbortSignal }) => {
        signals.push(opts.signal);
        return new Promise(() => undefined); // 模拟在途流永不完成
      }),
    } as unknown as ApiClient;
    const ready = vi.fn();
    const { unmount } = render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      void run?.start('q');
    });
    unmount();
    expect(signals[0]?.aborted).toBe(true);
  });

  it('cancel 中断在途流（abort 生效）并 POST cancel', async () => {
    const { client, calls } = makeClient(() => undefined);
    const ready = vi.fn();
    render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('hi');
    });
    await act(async () => {
      run?.cancel();
    });
    const runCall = calls.find((c) => c.path === '/api/sessions/s-1/run');
    expect(runCall?.signal?.aborted).toBe(true);
    const cancelCall = calls.find((c) => c.path === '/api/sessions/s-1/cancel');
    expect(cancelCall).toBeDefined();
  });

  it('切换会话即中止旧会话在途 run 流（串台根修①）：旧流 signal 落 aborted', async () => {
    // /sessions/:id 切换会话复用同一 ChatPage 实例（路由参数变更不卸载）——清理
    // 原先只挂卸载，在途 run 流便持续向已切走的页面派发事件（旧会话 SSE 增量
    // 渲染进新会话——串台）。本用例锁死：sessionId 变更即中止在途流
    const signals: Array<AbortSignal | undefined> = [];
    const client = {
      httpFetch: vi.fn(() => Promise.resolve(undefined)),
      sseFetch: vi.fn((_path: string, opts: { signal?: AbortSignal }) => {
        signals.push(opts.signal);
        return new Promise(() => undefined); // 模拟在途流永不完成
      }),
    } as unknown as ApiClient;
    const ready = vi.fn();
    const { rerender } = render(
      <ChatProvider>
        <SwitchHarness client={client} sessionId="s-1" onReady={ready} />
      </ChatProvider>,
    );
    const runA = ready.mock.calls[0]?.[0];
    await act(async () => {
      void runA?.start('q');
    });
    expect(signals[0]?.aborted).toBe(false);
    // 切到第二会话（不卸载组件——真实路由参数切换形态）：旧流立即中止
    rerender(
      <ChatProvider>
        <SwitchHarness client={client} sessionId="s-2" onReady={ready} />
      </ChatProvider>,
    );
    expect(signals[0]?.aborted).toBe(true);
  });

  it('切换会话后旧流迟到事件不进当前视图（串台根修②）：哨兵按流归属会话丢弃', async () => {
    // 哨兵兜迟到面：①切换提交到清理生效之间的到达事件（同帧窗口）；②切换后经
    // 异步链启动的过期流（审批回填 → run.start('') resume——POST 照发、显示丢弃，
    // run_started 不落 running）。本用例越过 abort 直接驱动旧流回调锁死哨兵面
    let laterEmit: ((type: string, payload?: Record<string, unknown>) => void) | null = null;
    const client = {
      httpFetch: vi.fn(() => Promise.resolve(undefined)),
      sseFetch: vi.fn(
        (_path: string, opts: { signal?: AbortSignal; onEvent: (e: unknown) => void }) => {
          opts.onEvent({ type: 'text_delta', delta: '切换前' });
          laterEmit = (type, payload) => opts.onEvent({ type, ...payload });
          return new Promise(() => undefined); // 流挂在途（不靠 EOF 收尾）
        },
      ),
    } as unknown as ApiClient;
    const ready = vi.fn();
    const { rerender, container, getByTestId } = render(
      <ChatProvider>
        <SwitchHarness client={client} sessionId="s-1" onReady={ready} />
      </ChatProvider>,
    );
    const runA = ready.mock.calls[0]?.[0];
    await act(async () => {
      void runA?.start('q');
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    // 切换前：会话 A 增量正常进视图
    expect(container.textContent).toContain('切换前');
    // 切到第二会话后驱动旧流事件：delta 与 run_started 一律丢弃——新会话视图
    // 不出现串台增量，running 不被旧流置位
    rerender(
      <ChatProvider>
        <SwitchHarness client={client} sessionId="s-2" onReady={ready} />
      </ChatProvider>,
    );
    await act(async () => {
      laterEmit?.('text_delta', { delta: '串台增量' });
      laterEmit?.('run_started', { runId: 'r-x' });
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    expect(container.textContent).not.toContain('串台增量');
    expect(getByTestId('running').textContent).toBe('false');
  });
});

describe('useChatState 装配', () => {
  it('dispatch apply 后 state 可读', async () => {
    // 偏差说明：brief 原稿在 render 期给外部闭包变量赋值作探针，违反 react-hooks/globals（v7），
    // 等价改为把 state 渲染进 DOM 后断言，语义不变（读到 running=true）。
    function Reader() {
      const state = useChatState();
      return <div data-testid="running">{String(state.running)}</div>;
    }
    function Writer() {
      const dispatch = useChatDispatch();
      return (
        <button
          onClick={() => dispatch({ type: 'apply', event: { type: 'run_started', runId: 'r-9' } })}
        >
          start
        </button>
      );
    }
    const { container, getByTestId } = render(
      <ChatProvider>
        <Reader />
        <Writer />
      </ChatProvider>,
    );
    expect(getByTestId('running').textContent).toBe('false');
    const btn = container.querySelector('button');
    await act(async () => {
      btn?.click();
    });
    expect(getByTestId('running').textContent).toBe('true');
  });
});

// ---------------------------------------------------------------------------
// useRunRestore（活跃 run 刷新恢复订阅）：运行态查询 → 挂 GET run/stream 续流 →
// 事件按既有 reducer 分发 → 终态回 idle（脱管终结面）
// ---------------------------------------------------------------------------
function RestoreHarness(props: { client: ApiClient; enabled: boolean }) {
  const state = useChatState();
  useRunRestore(props.client, 's-1', props.enabled);
  return (
    <div>
      <span data-testid="running">{String(state.running)}</span>
      <span data-testid="items">{JSON.stringify(state.items)}</span>
    </div>
  );
}

function makeRestoreClient(
  opts: {
    status?: { running: boolean; runId?: string };
    onEmit?: (emit: (e: Record<string, unknown>) => void) => void;
  } = {},
): { client: ApiClient; httpFetch: ReturnType<typeof vi.fn>; sseFetch: ReturnType<typeof vi.fn> } {
  const httpFetch = vi.fn((path: string) => {
    if (path === '/api/sessions/s-1/run') return Promise.resolve(opts.status ?? { running: false });
    return Promise.resolve(null);
  });
  const sseFetch = vi.fn((_path: string, o: { onEvent: (e: unknown) => void }) => {
    opts.onEmit?.((e) => o.onEvent(e));
    return Promise.resolve();
  });
  return { client: { httpFetch, sseFetch } as unknown as ApiClient, httpFetch, sseFetch };
}

describe('useRunRestore', () => {
  it('回放未装载（enabled=false）不查运行态不挂流', async () => {
    const { client, httpFetch, sseFetch } = makeRestoreClient();
    render(
      <ChatProvider>
        <RestoreHarness client={client} enabled={false} />
      </ChatProvider>,
    );
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(httpFetch).not.toHaveBeenCalled();
    expect(sseFetch).not.toHaveBeenCalled();
  });

  it('无活跃 run（running=false）只查运行态，不挂恢复流', async () => {
    const { client, httpFetch, sseFetch } = makeRestoreClient({ status: { running: false } });
    render(
      <ChatProvider>
        <RestoreHarness client={client} enabled={true} />
      </ChatProvider>,
    );
    await waitFor(() => expect(httpFetch).toHaveBeenCalledWith('/api/sessions/s-1/run'));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(sseFetch).not.toHaveBeenCalled();
  });

  it('running=true：dispatch run_started 恢复运行态 + 挂 GET run/stream（无请求体）+ 事件按既有 reducer 分发 + 终态回 idle', async () => {
    let emitRef: ((e: Record<string, unknown>) => void) | null = null;
    const { client, sseFetch } = makeRestoreClient({
      status: { running: true, runId: 'r-7' },
      onEmit: (emit) => {
        emitRef = emit;
      },
    });
    const { container } = render(
      <ChatProvider>
        <RestoreHarness client={client} enabled={true} />
      </ChatProvider>,
    );
    // 挂流前 run_started 已 dispatch：running 态恢复（Composer 打断按钮的输入面）
    await waitFor(() =>
      expect(container.querySelector('[data-testid="running"]')?.textContent).toBe('true'),
    );
    // 恢复流挂载：GET 版（无 json 请求体），路径为 /run/stream
    await waitFor(() => expect(sseFetch).toHaveBeenCalledTimes(1));
    const call = sseFetch.mock.calls[0] as unknown as [string, { json?: unknown }];
    expect(call[0]).toBe('/api/sessions/s-1/run/stream');
    expect(call[1].json).toBeUndefined();
    // 增量续流：delta 经合帧进入既有 reducer 消息流；终态回 idle
    await act(async () => {
      emitRef?.({ type: 'text_delta', delta: '刷新后续流' });
      emitRef?.({ type: 'run_finished', runId: 'r-7' });
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    await waitFor(() =>
      expect(container.querySelector('[data-testid="running"]')?.textContent).toBe('false'),
    );
    const items = JSON.parse(
      container.querySelector('[data-testid="items"]')?.textContent ?? '[]',
    ) as Array<{ kind: string; text?: string }>;
    expect(items.some((it) => it.kind === 'message' && it.text === '刷新后续流')).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// useSession 会话切换过渡（P1 审计 #4）：sessionId 变化即同步归零
// （session_switching），回放请求在途期间旧会话 items 不可见（骨架屏），
// 回包才重建——根治"切换瞬间闪旧会话内容"过渡态缺陷
// ---------------------------------------------------------------------------
function SessionHarness(props: { client: ApiClient; sessionId: string }) {
  useSession(props.client, props.sessionId);
  const state = useChatState();
  return (
    <div>
      <span data-testid="loaded">{String(state.loaded)}</span>
      <span data-testid="items">{JSON.stringify(state.items)}</span>
    </div>
  );
}

describe('useSession 会话切换过渡（P1 审计 #4）', () => {
  it('sessionId 变化即清空旧 items 回骨架屏，回放挂起期不闪旧会话内容', async () => {
    // 第一会话正常回包（带一条旧 items）；第二会话回放请求挂起（模拟慢网/大回放
    // ——切换瞬间旧 items 仍可见的竞态窗正是本用例锁死的行为面）
    const httpFetch = vi.fn((path: string) => {
      if (path.includes('/events')) {
        if (path.includes('s-1')) {
          return Promise.resolve({
            items: [{ kind: 'message', ordinal: 1n, role: 1, text: '旧会话内容', meta: null }],
          });
        }
        return new Promise(() => {}); // s-2 挂起：永不 resolve
      }
      return Promise.resolve({ id: path.includes('s-1') ? 's-1' : 's-2', title: '标题' });
    });
    const client = { httpFetch } as unknown as ApiClient;
    const { getByTestId, rerender } = render(
      <ChatProvider>
        <SessionHarness client={client} sessionId="s-1" />
      </ChatProvider>,
    );
    // 第一会话装载完成：loaded + 旧 items
    await waitFor(() => expect(getByTestId('loaded').textContent).toBe('true'));
    expect(getByTestId('items').textContent).toContain('旧会话内容');
    // 切到第二会话：同步归零——items 立即清空、骨架屏（loaded=false），
    // 不等回包（挂起的 s-2 回放不阻断断言）
    rerender(
      <ChatProvider>
        <SessionHarness client={client} sessionId="s-2" />
      </ChatProvider>,
    );
    expect(getByTestId('items').textContent).toBe('[]');
    expect(getByTestId('loaded').textContent).toBe('false');
  });
});

// ---------------------------------------------------------------------------
// useSubagentEvents 游标循环拉全（评审 I-1）：单页 200 窗截断尾部（148b576 落库
// 的子会话 assistant 报告行位于事件尾部）→ nextCursor 透传逐页续拉至空页，
// 尾部报告行必达；空页/游标回显同值即终止（防御服务端游标异常死循环）
// ---------------------------------------------------------------------------

/** 分页假 client：按请求 URL 的 cursor= 值查页表，记录请求序列。 */
function pagedClient(pages: Map<string, { items: unknown[]; nextCursor: string | null }>): {
  client: ApiClient;
  calls: string[];
} {
  const calls: string[] = [];
  const client = {
    httpFetch: vi.fn((path: string) => {
      calls.push(path);
      const cursor = path.match(/cursor=([^&]*)/)?.[1] ?? '';
      return Promise.resolve(pages.get(cursor) ?? { items: [], nextCursor: null });
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

describe('useSubagentEvents 游标循环拉全（评审 I-1：尾部报告行必达）', () => {
  it('单页窗截断场景逐页续拉：游标透传、尾部 assistant 报告行到达 items', async () => {
    const mk = (ordinal: bigint, text: string) => ({
      ordinal,
      kind: 'message',
      role: 2,
      text,
      meta: null,
      inputTokens: null,
      outputTokens: null,
      createdAt: '2026-12-09T00:00:00Z',
    });
    const childUuid = '33333333-3333-3333-3333-333333333333';
    // 三页形态：前两页各 200 条（满窗——服务端单页上限形态），尾页 1 条承载
    // 子会话报告行（不足页即止）
    const head = (base: bigint) =>
      Array.from({ length: 200 }, (_, i) => mk(base + BigInt(i), `工具流 ${base + BigInt(i)}`));
    const { client, calls } = pagedClient(
      new Map([
        ['', { items: head(1n), nextCursor: '200' }],
        ['200', { items: head(201n), nextCursor: '400' }],
        [
          '400',
          { items: [mk(401n, '调研完成：结论 A/B/C（子会话尾部报告行）')], nextCursor: '401' },
        ],
      ]),
    );
    const { result } = renderHook(() => useSubagentEvents(client, `subagent-${childUuid}`));
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.failed).toBe(false);
    // 游标透传序列：limit=200 首页满窗 → '200' 满窗 → '400' 尾页不足页即止
    //（剥前缀寻址 + 三页拉全）
    expect(calls).toEqual([
      `/api/sessions/${childUuid}/events?cursor=&limit=200`,
      `/api/sessions/${childUuid}/events?cursor=200&limit=200`,
      `/api/sessions/${childUuid}/events?cursor=400&limit=200`,
    ]);
    // 尾部报告行必达（I-1 核心）：items 含报告全文
    const texts = result.current.items.map((it) => (it.kind === 'message' ? it.text : ''));
    expect(texts.some((t) => t?.includes('子会话尾部报告行'))).toBe(true);
  });

  it('不足页即止：单页拉完（items < limit）不再续拉，恒一次请求', async () => {
    const mk = (ordinal: bigint, text: string) => ({
      ordinal,
      kind: 'message',
      role: 1,
      text,
      meta: null,
      inputTokens: null,
      outputTokens: null,
      createdAt: '2026-12-09T00:00:00Z',
    });
    const childUuid = '44444444-4444-4444-4444-444444444444';
    // 单页拉完（items=1 < limit=200，服务端空窗回显请求游标形态）——恒一次请求
    const { client, calls } = pagedClient(
      new Map([['', { items: [mk(1n, '唯一一行')], nextCursor: '1' }]]),
    );
    const { result } = renderHook(() => useSubagentEvents(client, `subagent-${childUuid}`));
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(calls).toEqual([`/api/sessions/${childUuid}/events?cursor=&limit=200`]);
    expect(result.current.items).toHaveLength(1);
    expect(result.current.failed).toBe(false);
  });
});

// ---- useSubagentSnapshots（G1 runEnded 补拉臂 + notice 到达自动刷新通道）----

/** 快照夹具（回读放行形态宽松——reducer 按 id 键整表替换，消费面只断言键数）。 */
const SUBAGENT_ROWS = [{ id: 'sa-1', status: 'running' }, { id: 'sa-2', status: 'queued' }];

function makeSubagentSnapshotClient(list: unknown): {
  client: ApiClient;
  calls: string[];
} {
  const calls: string[] = [];
  const client = {
    httpFetch: vi.fn((path: string) => {
      calls.push(path);
      return Promise.resolve(list);
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

/** 探针组件：挂 hook + 渲染快照表键数 + 暴露 refresh（notice 到达刷新通道）。 */
function SubagentProbe(props: {
  client: ApiClient;
  sessionId: string;
  enabled: boolean;
  runEnded: boolean;
}) {
  const { refresh } = useSubagentSnapshots(props.client, props.sessionId, props.enabled, props.runEnded);
  const subagents = useChatState().subagents;
  return (
    <div>
      <span data-testid="sa-count">{Object.keys(subagents).length}</span>
      <button data-testid="sa-refresh" onClick={() => refresh()}>
        refresh
      </button>
    </div>
  );
}

function renderProbe(client: ApiClient, runEnded: boolean) {
  return render(
    <ChatProvider>
      <SubagentProbe client={client} sessionId="s-1" enabled runEnded={runEnded} />
    </ChatProvider>,
  );
}

describe('useSubagentSnapshots runEnded 补拉臂（G1）', () => {
  it('挂载拉取一次并装载快照（enabled 门控）', async () => {
    const { client, calls } = makeSubagentSnapshotClient(SUBAGENT_ROWS);
    const { getByTestId } = renderProbe(client, true);
    await waitFor(() => expect(getByTestId('sa-count').textContent).toBe('2'));
    expect(calls).toEqual(['/api/sessions/s-1/subagents']);
  });

  it('enabled=false 不请求（能力位门控降级不挂卡不回读）', () => {
    const { client, calls } = makeSubagentSnapshotClient(SUBAGENT_ROWS);
    const { getByTestId } = render(
      <ChatProvider>
        <SubagentProbe client={client} sessionId="s-1" enabled={false} runEnded />
      </ChatProvider>,
    );
    expect(calls).toEqual([]);
    expect(getByTestId('sa-count').textContent).toBe('0');
  });

  it('runEnded false→true 补拉一次；运行期（false 保持）与同值重跑不拉', async () => {
    const { client, calls } = makeSubagentSnapshotClient(SUBAGENT_ROWS);
    const { getByTestId, rerender } = renderProbe(client, false);
    // 挂载臂（runEnded=false 同值也拉——挂载必拉口径）
    await waitFor(() => expect(getByTestId('sa-count').textContent).toBe('2'));
    expect(calls).toHaveLength(1);
    // 运行开始（true→false）不拉；运行中同值重跑不拉（对照：owner 竞态丢帧形态
    // 期间无补拉——负例由 ChatPage.subagentPill 测试在页面级锁定徽标不出现）
    rerender(
      <ChatProvider>
        <SubagentProbe client={client} sessionId="s-1" enabled runEnded={false} />
      </ChatProvider>,
    );
    expect(calls).toHaveLength(1);
    // 回合结束 false→true：补拉
    rerender(
      <ChatProvider>
        <SubagentProbe client={client} sessionId="s-1" enabled runEnded />
      </ChatProvider>,
    );
    await waitFor(() => expect(calls).toHaveLength(2));
    // 终态后同值重跑不再拉
    rerender(
      <ChatProvider>
        <SubagentProbe client={client} sessionId="s-1" enabled runEnded />
      </ChatProvider>,
    );
    expect(calls).toHaveLength(2);
  });

  it('refresh 手动触发拉取（steerNote 置位=notice 到达的宿主侧通道）', async () => {
    const { client, calls } = makeSubagentSnapshotClient(SUBAGENT_ROWS);
    const { getByTestId } = renderProbe(client, true);
    await waitFor(() => expect(calls).toHaveLength(1));
    await act(async () => {
      getByTestId('sa-refresh').click();
    });
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(getByTestId('sa-count').textContent).toBe('2');
  });
});
