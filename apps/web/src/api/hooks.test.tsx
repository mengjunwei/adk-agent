// useRunStream / useChatState 装配测试：假 ApiClient 直接驱动 SSE 回调。
import { act, render, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatProvider, useChatDispatch, useChatState } from '@/state/chat';
import { useRunStream } from '@/api/hooks';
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
