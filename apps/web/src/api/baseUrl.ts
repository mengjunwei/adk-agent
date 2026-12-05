// API 地址运行时发现（设计 §4.2）：先同源 /api/health（桌面/服务器同源托管皆命中），
// 失败则读用户配置的远程地址，再失败进入 unconfigured 引导配置。
export type BaseURLResolution =
  | { kind: 'same-origin'; baseURL: '' }
  | { kind: 'remote'; baseURL: string }
  | { kind: 'unconfigured' };

export const REMOTE_BASE_KEY = 'adk.remoteBase';

async function sameOriginHealthy(fetchImpl: typeof fetch): Promise<boolean> {
  try {
    const res = await fetchImpl('/api/health', { method: 'GET' });
    if (!res.ok) return false;
    // 信封校验：命中统一信封 code=0 才算同源后端。vite dev 未配 /api 代理时 SPA fallback
    // 会把 /api/health 以 200 HTML 兜底（res.ok 为真），仅查状态码会误判 same-origin。
    const body = (await res.json().catch(() => null)) as { code?: unknown } | null;
    return body !== null && body.code === 0;
  } catch {
    return false;
  }
}

export async function resolveBaseURL(
  fetchImpl: typeof fetch = globalThis.fetch,
): Promise<BaseURLResolution> {
  if (await sameOriginHealthy(fetchImpl)) return { kind: 'same-origin', baseURL: '' };
  try {
    const remote = localStorage.getItem(REMOTE_BASE_KEY);
    if (remote && remote.length > 0) return { kind: 'remote', baseURL: remote.replace(/\/+$/, '') };
  } catch {
    // localStorage 不可用：视同未配置
  }
  return { kind: 'unconfigured' };
}
