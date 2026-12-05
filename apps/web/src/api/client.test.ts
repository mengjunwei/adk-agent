import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiError } from '@/api/client';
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
