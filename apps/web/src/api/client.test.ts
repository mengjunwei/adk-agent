import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiError } from '@/api/client';
import { DEAD_SCOPE_DEBOUNCE_MS, resetDeadScopeForTest } from '@/auth/meStore';
import type { SseEvent } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

function envelope(code: number, data?: unknown): Response {
  const body = JSON.stringify({
    code,
    message: code === 0 ? 'ok' : '业务错误',
    data: data ?? null,
  });
  return new Response(body, {
    status: code === 0 ? 200 : 400,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** SSE 流响应：逐帧编码为 text/event-stream 响应体（测试禁真实网络，mock ReadableStream） */
function sseStreamResponse(frames: string[]): Response {
  const encoder = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const f of frames) controller.enqueue(encoder.encode(f));
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { 'Content-Type': 'text/event-stream' },
  });
}

beforeEach(() => {
  tokenStore.save('access-1', 'refresh-1');
});

describe('ApiClient.httpFetch 信封解包', () => {
  it('code=0 时返回 data 字段', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(0, { id: 's-1', title: '会话' }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const data = await client.httpFetch<{ id: string; title: string }>('/api/sessions/s-1');
    expect(data.id).toBe('s-1');
  });

  it('code!=0 时抛 ApiError 且携带错误信封', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(4001));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions/nope').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) expect(err.envelope.code).toBe(4001);
  });

  it('401 时先 refresh 轮换再重放原请求一次并成功', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockResolvedValueOnce(
        new Response(
          '{"code":0,"message":"ok","data":{"accessToken":"access-2","refreshToken":"refresh-2"}}',
          {
            status: 200,
          },
        ),
      )
      .mockResolvedValueOnce(envelope(0, { ok: true }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const data = await client.httpFetch<{ ok: boolean }>('/api/sessions');
    expect(data.ok).toBe(true);
    expect(fetchImpl).toHaveBeenCalledTimes(3);
    // 第三次调用是重放请求，必须带新 token
    const retried = fetchImpl.mock.calls[2];
    if (retried) {
      const headers = retried[1]?.headers as Record<string, string>;
      expect(headers['Authorization']).toBe('Bearer access-2');
    }
    expect(tokenStore.accessToken).toBe('access-2');
  });

  it('refresh 也失败时清空 token 并抛 401 ApiError', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockResolvedValue(new Response('{"code":2003,"message":"凭证错误"}', { status: 401 }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) expect(err.status).toBe(401);
    expect(tokenStore.accessToken).toBeNull();
  });

  it('并发 401 时 refresh 单飞：端点仅调用一次且两请求均成功重放', async () => {
    let refreshCalls = 0;
    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/auth/refresh')) {
        // 轮换语义：第二次独立 refresh（携已被作废的旧 token）必然失败——单飞锁防此竞争
        refreshCalls += 1;
        return new Response(
          '{"code":0,"message":"ok","data":{"accessToken":"access-2","refreshToken":"refresh-2"}}',
          { status: 200 },
        );
      }
      const headers = (init?.headers ?? {}) as Record<string, string>;
      if (headers['Authorization'] !== 'Bearer access-2') {
        return new Response('{"code":2001,"message":"未认证"}', { status: 401 });
      }
      return envelope(0, { ok: true });
    });
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const [a, b] = await Promise.all([
      client.httpFetch<{ ok: boolean }>('/api/sessions'),
      client.httpFetch<{ ok: boolean }>('/api/sessions'),
    ]);
    expect(a.ok).toBe(true);
    expect(b.ok).toBe(true);
    expect(refreshCalls).toBe(1);
    // 两请求共享同一次轮换结果，新 token 未被失败分支 clear
    expect(tokenStore.accessToken).toBe('access-2');
    expect(tokenStore.refreshToken).toBe('refresh-2');
  });

  it('refresh 成功但重放仍 401 时不再二次重试（fetch 共 3 次）', async () => {
    const unauthorized = () => new Response('{"code":2001,"message":"未认证"}', { status: 401 });
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(unauthorized())
      .mockResolvedValueOnce(
        new Response(
          '{"code":0,"message":"ok","data":{"accessToken":"access-2","refreshToken":"refresh-2"}}',
          { status: 200 },
        ),
      )
      .mockImplementation(unauthorized);
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(fetchImpl).toHaveBeenCalledTimes(3);
    // 不再触发第二轮 refresh，token 保持在轮换后的新值
    expect(tokenStore.accessToken).toBe('access-2');
  });

  it('refresh 网络异常归一 9001 ApiError 且不清 token', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockRejectedValueOnce(new TypeError('网络断开'));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.envelope.code).toBe(9001);
      expect(err.envelope.message).toBe('刷新令牌请求失败');
    }
    // 网络故障不等于凭证失效：不清 token
    expect(tokenStore.accessToken).toBe('access-1');
    expect(tokenStore.refreshToken).toBe('refresh-1');
  });

  it('响应 code 非 number（信封不合法）时归一 9001 错误信封', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":"0","message":"伪信封","data":{"ok":true}}', {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch<{ ok: boolean }>('/api/sessions').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.envelope.code).toBe(9001);
      expect(err.status).toBe(200);
    }
  });

  it('错误响应带 detail/traceId 字段时透传到 ApiError.envelope', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(
        new Response(
          '{"code":4001,"message":"业务错误","detail":{"sessionId":"s-1"},"traceId":"trace-abc"}',
          { status: 400 },
        ),
      );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions/nope').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.envelope.code).toBe(4001);
      expect(err.envelope.detail).toEqual({ sessionId: 's-1' });
      expect(err.envelope.traceId).toBe('trace-abc');
    }
  });
});

describe('ApiClient.sseFetch', () => {
  it('json 通道透传：fetch 收到 POST + JSON body + Content-Type/Bearer/Accept（run 端点形态）', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(sseStreamResponse(['event: run_started\ndata: {"runId":"r-1"}\n\n']));
    const client = new ApiClient({ baseURL: 'http://api.test', fetchImpl });
    await client.sseFetch('/api/sessions/s-1/run', {
      json: { messages: [{ role: 'user', text: '你好' }] },
      onEvent: () => undefined,
    });
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('http://api.test/api/sessions/s-1/run');
    // 服务端唯一 SSE 端点为 POST（axum Json<RunRequest>），GET 会被 405 拒绝
    expect(init.method).toBe('POST');
    expect(init.body).toBe(JSON.stringify({ messages: [{ role: 'user', text: '你好' }] }));
    const headers = init.headers as Record<string, string>;
    expect(headers['Content-Type']).toBe('application/json');
    expect(headers['Accept']).toBe('text/event-stream');
    expect(headers['Authorization']).toBe('Bearer access-1');
  });

  it('event: 行映射为 SseEvent.type，data: JSON 反序列化为其余字段', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(sseStreamResponse(['event: text_delta\ndata: {"delta":"A"}\n\n']));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const events: SseEvent[] = [];
    await client.sseFetch('/api/sessions/s-1/run', {
      onEvent: (e) => events.push(e),
    });
    expect(events).toEqual([{ type: 'text_delta', delta: 'A' }]);
  });

  it('data 非 JSON 的帧静默丢弃（不派发），合法帧正常派发', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(
        sseStreamResponse([
          'event: keep-alive\ndata: not-json\n\n',
          'event: run_finished\ndata: {"runId":"r-2"}\n\n',
        ]),
      );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const events: SseEvent[] = [];
    await client.sseFetch('/api/sessions/s-1/run', {
      onEvent: (e) => events.push(e),
    });
    expect(events.length).toBe(1);
    expect(events[0]?.type).toBe('run_finished');
  });

  it('非 2xx 合法错误信封归一 ApiError（错误形态与 REST 统一）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":4002,"message":"会话已有进行中的 run","detail":null,"traceId":"t-1"}', {
        status: 409,
      }),
    );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client
      .sseFetch('/api/sessions/s-1/run', {
        onEvent: () => undefined,
      })
      .catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.status).toBe(409);
      expect(err.envelope.code).toBe(4002);
      expect(err.envelope.message).toBe('会话已有进行中的 run');
      expect(err.envelope.traceId).toBe('t-1');
    }
  });

  it('非 2xx 非 JSON 响应体归一 9001 兜底信封 ApiError', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(new Response('<html>gateway error</html>', { status: 502 }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client
      .sseFetch('/api/sessions/s-1/run', {
        onEvent: () => undefined,
      })
      .catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.status).toBe(502);
      expect(err.envelope.code).toBe(9001);
      expect(err.envelope.message).toBe('SSE 连接失败：HTTP 502');
    }
  });
});

describe('ApiClient.askAnswer（goal P2 ask_user 文本回答通道）', () => {
  it('POST /api/ask-answer：请求体对齐 wire::dto::AskAnswerRequest{approvalId, answer}', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(0, {}));
    const client = new ApiClient({ baseURL: 'http://api.test', fetchImpl });
    await client.askAnswer('call-x1', '周三下午 3 点');
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('http://api.test/api/ask-answer');
    expect(init.method).toBe('POST');
    expect(init.body).toBe(JSON.stringify({ approvalId: 'call-x1', answer: '周三下午 3 点' }));
    const headers = init.headers as Record<string, string>;
    expect(headers['Content-Type']).toBe('application/json');
    expect(headers['Authorization']).toBe('Bearer access-1');
  });

  it('200+4101 幂等回执（code!=0）经 httpFetch 归一 ApiError 抛出', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":4101,"message":"run 已结束，回答已幂等丢弃"}', { status: 200 }),
    );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.askAnswer('call-x1', '答').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.envelope.code).toBe(4101);
      expect(err.status).toBe(200);
    }
  });
});

describe('ApiClient 死租户防护（批③：404+3002 → /me 自愈，原请求不重试）', () => {
  function deadEnvelope(): Response {
    // 防探测合并语义：与真实 404-不存在同形态，无新码
    return new Response('{"code":3002,"message":"资源不存在或不可访问"}', { status: 404 });
  }

  afterEach(() => {
    resetDeadScopeForTest();
    vi.useRealTimers();
  });

  it('REST 命中 404+3002：抛 ApiError 且不重试原请求，防抖后刷新 /me 恰一次', async () => {
    vi.useFakeTimers();
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(deadEnvelope())
      .mockResolvedValue(new Response('{"code":0,"message":"ok","data":null}', { status: 200 }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/teams/tm-dead/skills').catch((e: unknown) => e);
    // 错误照常抛给调用方（自行呈现），且未重试原请求（fetch 仅 1 次：防抖窗口内 /me 未发）
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.status).toBe(404);
      expect(err.envelope.code).toBe(3002);
    }
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS);
    // 自愈：恰好一次 /me（原请求未重试、未放大）
    expect(fetchImpl).toHaveBeenCalledTimes(2);
    expect(String(fetchImpl.mock.calls[1]?.[0])).toContain('/api/auth/me');
  });

  it('死 id 缓存清理：值等于路径死 team id 的 adk.last* 键即时移除，其余保留', async () => {
    localStorage.setItem('adk.lastResourceTeamId', 'tm-dead');
    localStorage.setItem('adk.lastCreateTeam', 'tm-dead');
    localStorage.setItem('adk.lastProjectTeamId', 'tm-other');
    const fetchImpl = vi.fn().mockResolvedValue(deadEnvelope());
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.httpFetch('/api/teams/tm-dead/members').catch(() => undefined);
    // 清理即时生效（不等防抖窗口）
    expect(localStorage.getItem('adk.lastResourceTeamId')).toBeNull();
    expect(localStorage.getItem('adk.lastCreateTeam')).toBeNull();
    expect(localStorage.getItem('adk.lastProjectTeamId')).toBe('tm-other');
  });

  it('SSE run 流命中 404+3002：归一 ApiError 且防抖后同样刷新 /me', async () => {
    vi.useFakeTimers();
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(
        new Response('{"code":3002,"message":"资源不存在或不可访问"}', { status: 404 }),
      )
      .mockResolvedValue(new Response('{"code":0,"message":"ok","data":null}', { status: 200 }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client
      .sseFetch('/api/sessions/s-1/run', { onEvent: () => undefined })
      .catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) {
      expect(err.status).toBe(404);
      expect(err.envelope.code).toBe(3002);
    }
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(DEAD_SCOPE_DEBOUNCE_MS);
    expect(fetchImpl).toHaveBeenCalledTimes(2);
    expect(String(fetchImpl.mock.calls[1]?.[0])).toContain('/api/auth/me');
  });
});

describe('ApiClient.logout（B2 退出登录携带 refreshToken）', () => {
  it('POST /api/auth/logout：请求体携带 tokenStore 当前 refreshToken 与 Bearer', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(0, {}));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.logout();
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [path, init] = fetchImpl.mock.calls[0] as unknown as [string, RequestInit];
    expect(path).toBe('/api/auth/logout');
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body as string)).toEqual({ refreshToken: 'refresh-1' });
    const headers = init.headers as Record<string, string>;
    expect(headers['Authorization']).toBe('Bearer access-1');
  });

  it('本地无 refreshToken 时不发请求直接返回（无可吊销会话）', async () => {
    tokenStore.clear();
    const fetchImpl = vi.fn();
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.logout();
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it('401 触发轮换后重发，请求体携带轮换后的新 refreshToken', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockResolvedValueOnce(
        new Response(
          '{"code":0,"message":"ok","data":{"accessToken":"access-2","refreshToken":"refresh-2"}}',
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(envelope(0, {}));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.logout();
    expect(fetchImpl).toHaveBeenCalledTimes(3);
    const resent = fetchImpl.mock.calls[2] as unknown as [string, RequestInit];
    expect(JSON.parse(resent[1].body as string)).toEqual({ refreshToken: 'refresh-2' });
    expect((resent[1].headers as Record<string, string>)['Authorization']).toBe('Bearer access-2');
    expect(tokenStore.accessToken).toBe('access-2');
  });

  it('服务端拒绝（code!=0）抛 ApiError 且不清本地 token（清理由调用方决定）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(4001));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.logout().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) expect(err.envelope.code).toBe(4001);
    expect(tokenStore.refreshToken).toBe('refresh-1');
  });
});

// item 316 G7 F-3：附件库/会话附件两个列表方法（query snake_case 契约序列化）
describe('ApiClient 附件列表（listAttachments / listSessionAttachments）', () => {
  it('listAttachments：全参数按后端契约序列化（scope/kind/origin/session_id/q/before/limit）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(0, { items: [], nextCursor: null }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.listAttachments({
      scope: 'shared',
      kind: 1,
      origin: 2,
      session_id: 's-1',
      q: '报告',
      before: '2026-12-31T10:00:00Z|a-1',
      limit: 40,
    });
    const url = String((fetchImpl.mock.calls[0] as unknown as [string])[0]);
    expect(url).toBe(
      `/api/attachments?scope=shared&kind=1&origin=2&session_id=s-1&q=${encodeURIComponent('报告')}&before=${encodeURIComponent('2026-12-31T10:00:00Z|a-1')}&limit=40`,
    );
  });

  it('listAttachments：缺省空查询不带问号；origin=0（其他）保留', async () => {
    const fetchImpl = vi.fn(() => Promise.resolve(envelope(0, { items: [], nextCursor: null })));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.listAttachments();
    expect((fetchImpl.mock.calls[0] as unknown as [string])[0]).toBe('/api/attachments');
    await client.listAttachments({ origin: 0, session_id: 'none' });
    expect((fetchImpl.mock.calls[1] as unknown as [string])[0]).toBe(
      '/api/attachments?origin=0&session_id=none',
    );
  });

  it('listSessionAttachments：路径带会话 id + kind/before/limit（无 scope/session_id）', async () => {
    const fetchImpl = vi.fn(() => Promise.resolve(envelope(0, { items: [], nextCursor: null })));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    await client.listSessionAttachments('s-9', { kind: 3, before: 'cur-1', limit: 40 });
    expect((fetchImpl.mock.calls[0] as unknown as [string])[0]).toBe(
      '/api/sessions/s-9/attachments?kind=3&before=cur-1&limit=40',
    );
    await client.listSessionAttachments('s-9');
    expect((fetchImpl.mock.calls[1] as unknown as [string])[0]).toBe('/api/sessions/s-9/attachments');
  });
});
