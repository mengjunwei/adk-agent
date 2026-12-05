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
    return res.ok;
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
