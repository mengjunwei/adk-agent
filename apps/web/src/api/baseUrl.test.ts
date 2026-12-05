import { describe, expect, it, vi } from 'vitest';
import { resolveBaseURL } from '@/api/baseUrl';

function okHealth(): Promise<Response> {
  return Promise.resolve(new Response('{"code":0,"message":"ok"}', { status: 200 }));
}

describe('resolveBaseURL 发现顺序', () => {
  it('同源 /api/health 可达时返回 same-origin', async () => {
    const fetchImpl = vi.fn().mockImplementation(() => okHealth());
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('same-origin');
    expect(fetchImpl).toHaveBeenCalledWith('/api/health', expect.anything());
  });

  it('同源失败且存有远程地址时返回 remote', async () => {
    localStorage.setItem('adk.remoteBase', 'https://cluster.example.com');
    const fetchImpl = vi.fn().mockRejectedValue(new TypeError('fail'));
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('remote');
    if (r.kind === 'remote') expect(r.baseURL).toBe('https://cluster.example.com');
  });

  it('两者皆无时返回 unconfigured 提示配置', async () => {
    const fetchImpl = vi.fn().mockRejectedValue(new TypeError('fail'));
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('unconfigured');
  });
});
