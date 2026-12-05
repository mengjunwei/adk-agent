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
});
