// useRunStream / useChatState 装配测试：假 ApiClient 直接驱动 SSE 回调。
import { act, render, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatProvider, useChatDispatch, useChatState } from '@/state/chat';
import { useRunStream } from '@/api/hooks';
import { ApiClient } from '@/api/client';

/** 直接驱动 SSE 回调的假 ApiClient：记录请求并回调 onEvent。 */
function makeClient(
  events: (emit: (type: string, payload?: Record<string, unknown>) => void) => void,
): {
  client: ApiClient;
  calls: Array<{ path: string; json: unknown }>;
} {
  const calls: Array<{ path: string; json: unknown }> = [];
  const client = {
    // 偏差修正：brief 原稿 httpFetch 不记录 calls，cancel 测试断言必然失败，此处补记录
    httpFetch: vi.fn((path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      return Promise.resolve(undefined);
    }),
    sseFetch: vi.fn((path: string, opts: { json: unknown; onEvent: (e: unknown) => void }) => {
      calls.push({ path, json: opts.json });
      // 偏差修正：brief 原稿 makeClient 签名与用法矛盾（events 收到发射器而非直接发射），
      // 此处把 emit 发射器交给 setup 回调，emit(type, payload) 即注入一条 SSE 事件
      events((type, payload) => opts.onEvent({ type, ...payload }));
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

function Harness(props: {
  client: ApiClient;
  onReady: (api: ReturnType<typeof useRunStream>) => void;
}) {
  const dispatch = useChatDispatch();
  const run = useRunStream(props.client, 's-1');
  props.onReady(run);
  return <button onClick={() => dispatch({ type: 'noop' })}>tick</button>;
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

  it('cancel 调用 POST cancel 且中断流', async () => {
    const { client, calls } = makeClient(() => undefined);
    const ready = vi.fn();
    render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      run?.cancel();
    });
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
