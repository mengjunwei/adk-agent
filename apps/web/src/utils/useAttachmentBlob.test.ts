// 共享字节通道 useAttachmentBlob（item 282 A-3）：Bearer fetch /api/files/{id} →
// blob objectURL → 卸载/切换 revoke；无 fileId 不发请求；失败静默落 failed。
// item 318 F1：同 fileId 共享去重（并发单飞 / 引用计数回收 / 失败共享与重试 / 登出清缓存）。
import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { tokenStore } from '@/auth/tokenStore';
import { fetchFile, useAttachmentBlob } from '@/utils/useAttachmentBlob';

afterEach(() => {
  tokenStore.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('useAttachmentBlob 共享字节通道', () => {
  it('无 fileId：不 fetch、不 loading、不 failed', () => {
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    const { result } = renderHook(() => useAttachmentBlob(undefined));
    expect(fetchMock).not.toHaveBeenCalled();
    expect(result.current).toEqual({ url: null, loading: false, failed: false });
  });

  it('有 fileId：带 Bearer 头 fetch → blob objectURL；卸载即 revoke', async () => {
    tokenStore.save('access-token-1', 'refresh-token-1');
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) });
    vi.stubGlobal('fetch', fetchMock);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const { result, unmount } = renderHook(() => useAttachmentBlob('file-42'));
    expect(result.current).toEqual({ url: null, loading: true, failed: false });
    await waitFor(() => {
      expect(result.current.url).not.toBeNull();
    });
    expect(fetchMock).toHaveBeenCalledWith('/api/files/file-42', {
      headers: { Authorization: 'Bearer access-token-1' },
    });
    expect(result.current).toEqual({ url: result.current.url, loading: false, failed: false });
    const url = result.current.url as string;
    expect(url).toContain('blob:');
    unmount();
    expect(revoke).toHaveBeenCalledWith(url);
  });

  it('!ok（403/404）：failed=true、url=null，不抛错', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, blob: () => Promise.reject() }));
    const { result } = renderHook(() => useAttachmentBlob('file-403'));
    await waitFor(() => {
      expect(result.current.failed).toBe(true);
    });
    expect(result.current).toEqual({ url: null, loading: false, failed: true });
  });

  it('切换 fileId：旧结果不冒充新结果（派生 loading 直至新 blob 就绪），旧 objectURL 被 revoke', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) });
    vi.stubGlobal('fetch', fetchMock);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const { result, rerender } = renderHook(({ id }: { id: string }) => useAttachmentBlob(id), {
      initialProps: { id: 'file-a' },
    });
    await waitFor(() => {
      expect(result.current.url).not.toBeNull();
    });
    const firstUrl = result.current.url as string;
    rerender({ id: 'file-b' });
    expect(revoke).toHaveBeenCalledWith(firstUrl);
    expect(result.current.loading).toBe(true);
    await waitFor(() => {
      expect(result.current.url).not.toBeNull();
    });
    expect(fetchMock).toHaveBeenLastCalledWith('/api/files/file-b', { headers: undefined });
    expect(result.current.url).not.toBe(firstUrl);
  });

  it('fetchFile：!ok 抛出带状态的消息（下载胶囊等调用方自行降级）', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, status: 403 }));
    await expect(fetchFile('file-x')).rejects.toThrow('/api/files/file-x → 403');
  });
});

// ---- item 318 F1：同 fileId 共享缓存（同卡全卡 + 产物条缩略图双请求去重）----
describe('useAttachmentBlob 同 fileId 共享缓存（item 318 F1）', () => {
  function okFetch(blob: Blob) {
    return vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) });
  }

  it('同一 fileId 两处并发挂载：只发一次 GET，共用同一 blob URL；一处卸载不 revoke，全部卸载才 revoke', async () => {
    tokenStore.save('access-token-1', 'refresh-token-1');
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = okFetch(blob);
    vi.stubGlobal('fetch', fetchMock);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-shared'));
    const b = renderHook(() => useAttachmentBlob('file-shared'));
    await waitFor(() => {
      expect(a.result.current.url).not.toBeNull();
      expect(b.result.current.url).not.toBeNull();
    });
    // 并发 in-flight 去重：两处挂载共享一次 GET
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(a.result.current.url).toBe(b.result.current.url);
    expect(a.result.current).toEqual({ url: a.result.current.url, loading: false, failed: false });
    const sharedUrl = a.result.current.url as string;
    // 一处卸载：引用计数未归零，URL 不 revoke，另一处仍可用
    a.unmount();
    expect(revoke).not.toHaveBeenCalled();
    expect(b.result.current.url).toBe(sharedUrl);
    // 最后一个消费者卸载：才 revoke
    b.unmount();
    expect(revoke).toHaveBeenCalledTimes(1);
    expect(revoke).toHaveBeenCalledWith(sharedUrl);
  });

  it('先后挂载（后到者共享已就绪 URL）：仍只发一次 GET', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = okFetch(blob);
    vi.stubGlobal('fetch', fetchMock);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-late'));
    await waitFor(() => expect(a.result.current.url).not.toBeNull());
    const firstUrl = a.result.current.url as string;
    const b = renderHook(() => useAttachmentBlob('file-late'));
    await waitFor(() => expect(b.result.current.url).not.toBeNull());
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(b.result.current.url).toBe(firstUrl);
    b.unmount();
    expect(revoke).not.toHaveBeenCalled();
    a.unmount();
    expect(revoke).toHaveBeenCalledWith(firstUrl);
  });

  it('并发失败共享 + 重试：两处并发只对应一次失败；失败后新消费者触发重试，成功后三处共用新 URL', async () => {
    // 延迟 resolve：保证两处挂载都落在同一次在途请求窗口内（真并发单飞）
    let resolveFirst!: (v: unknown) => void;
    const failFetch = vi.fn().mockReturnValue(
      new Promise((resolve) => {
        resolveFirst = resolve;
      }),
    );
    vi.stubGlobal('fetch', failFetch);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-retry'));
    const b = renderHook(() => useAttachmentBlob('file-retry'));
    await waitFor(() => expect(failFetch).toHaveBeenCalledTimes(1));
    act(() => {
      resolveFirst({ ok: false, blob: () => Promise.reject(new Error('nope')) });
    });
    await waitFor(() => {
      expect(a.result.current.failed).toBe(true);
      expect(b.result.current.failed).toBe(true);
    });
    // 并发失败共享：只有一次 GET；两处都落 failed 回落态
    expect(failFetch).toHaveBeenCalledTimes(1);
    expect(a.result.current).toEqual({ url: null, loading: false, failed: true });
    expect(b.result.current).toEqual({ url: null, loading: false, failed: true });

    // 失败后新消费者挂载 → 触发一次重试（在挂消费者共享结果）
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const okFetch2 = okFetch(blob);
    vi.stubGlobal('fetch', okFetch2);
    const c = renderHook(() => useAttachmentBlob('file-retry'));
    await waitFor(() => {
      expect(c.result.current.url).not.toBeNull();
      expect(a.result.current.url).not.toBeNull();
      expect(b.result.current.url).not.toBeNull();
    });
    expect(okFetch2).toHaveBeenCalledTimes(1);
    const sharedUrl = c.result.current.url as string;
    expect(a.result.current.url).toBe(sharedUrl);
    expect(b.result.current.url).toBe(sharedUrl);
    expect(a.result.current.failed).toBe(false);
    // 三个消费者仍挂载：卸载前两个不 revoke，最后一个卸载才 revoke
    a.unmount();
    b.unmount();
    expect(revoke).not.toHaveBeenCalled();
    c.unmount();
    expect(revoke).toHaveBeenCalledWith(sharedUrl);
  });

  it('重试再失败不循环重拉；全部释放后下次挂载重新拉取', async () => {
    const failFetch = vi
      .fn()
      .mockResolvedValue({ ok: false, blob: () => Promise.reject(new Error('nope')) });
    vi.stubGlobal('fetch', failFetch);
    const a = renderHook(() => useAttachmentBlob('file-again'));
    await waitFor(() => expect(a.result.current.failed).toBe(true));
    expect(failFetch).toHaveBeenCalledTimes(1);
    // 失败后新消费 → 重试一次；再失败后不循环
    const b = renderHook(() => useAttachmentBlob('file-again'));
    await waitFor(() => expect(failFetch).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(b.result.current.loading).toBe(false));
    expect(a.result.current).toEqual({ url: null, loading: false, failed: true });
    expect(b.result.current).toEqual({ url: null, loading: false, failed: true });
    expect(failFetch).toHaveBeenCalledTimes(2);
    a.unmount();
    b.unmount();
    // 全部释放（条目移除）后下次挂载重新拉取
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const okFetch2 = okFetch(blob);
    vi.stubGlobal('fetch', okFetch2);
    const c = renderHook(() => useAttachmentBlob('file-again'));
    await waitFor(() => expect(c.result.current.url).not.toBeNull());
    expect(okFetch2).toHaveBeenCalledTimes(1);
    c.unmount();
  });

  it('登出/切换用户清缓存：tokenStore.clear() 立即 revoke 并清空缓存，下一用户重新拉取不复用上一用户 URL', async () => {
    tokenStore.save('token-user-a', 'refresh-a');
    const blobA = new Blob(['user-a'], { type: 'image/png' });
    const fetchA = okFetch(blobA);
    vi.stubGlobal('fetch', fetchA);
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-user'));
    await waitFor(() => expect(a.result.current.url).not.toBeNull());
    const urlA = a.result.current.url as string;
    expect(fetchA).toHaveBeenCalledWith('/api/files/file-user', {
      headers: { Authorization: 'Bearer token-user-a' },
    });
    // 登出：tokenStore.clear() 同步 revoke 全部缓存 URL 并清空缓存
    act(() => {
      tokenStore.clear();
    });
    expect(revoke).toHaveBeenCalledWith(urlA);
    a.unmount();
    // 切换用户：新 token 重新拉取，得到新 URL（不复用上一用户 blob）
    tokenStore.save('token-user-b', 'refresh-b');
    const blobB = new Blob(['user-b'], { type: 'image/png' });
    const fetchB = okFetch(blobB);
    vi.stubGlobal('fetch', fetchB);
    const b = renderHook(() => useAttachmentBlob('file-user'));
    await waitFor(() => expect(b.result.current.url).not.toBeNull());
    expect(fetchB).toHaveBeenCalledWith('/api/files/file-user', {
      headers: { Authorization: 'Bearer token-user-b' },
    });
    expect(b.result.current.url).not.toBe(urlA);
    b.unmount();
  });

  it('F-1 原地清会话（refresh 被拒 / RequireAuth 不重渲染）：在挂消费者收敛为 failed 占位，不持 dead URL', async () => {
    tokenStore.save('token-a', 'refresh-a');
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    vi.stubGlobal('fetch', okFetch(blob));
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-inplace'));
    const b = renderHook(() => useAttachmentBlob('file-inplace'));
    await waitFor(() => {
      expect(a.result.current.url).not.toBeNull();
      expect(b.result.current.url).not.toBeNull();
    });
    const deadUrl = a.result.current.url as string;
    // tokenStore.clear() 原地清会话（不卸载消费者）：缓存清空通知在挂监听者
    act(() => {
      tokenStore.clear();
    });
    // 缓存清空即 revoke
    expect(revoke).toHaveBeenCalledTimes(1);
    expect(revoke).toHaveBeenCalledWith(deadUrl);
    // 两处在挂消费者状态立即收敛为 failed 占位：url 清空（不持 revoked blob URL）、loading 归零
    expect(a.result.current).toEqual({ url: null, loading: false, failed: true });
    expect(b.result.current).toEqual({ url: null, loading: false, failed: true });
    // 卸载幂等：不二次 revoke
    a.unmount();
    b.unmount();
    expect(revoke).toHaveBeenCalledTimes(1);
  });

  it('F-1 在途挂载遇原地清会话：收敛为 failed 占位，迟到成功结果被丢弃不建 URL', async () => {
    let resolveFetch!: (v: unknown) => void;
    const fetchMock = vi.fn().mockReturnValue(
      new Promise((resolve) => {
        resolveFetch = resolve;
      }),
    );
    vi.stubGlobal('fetch', fetchMock);
    const create = vi.spyOn(URL, 'createObjectURL').mockImplementation(() => 'blob:late-url');
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const a = renderHook(() => useAttachmentBlob('file-inplace-pending'));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    expect(a.result.current).toEqual({ url: null, loading: true, failed: false });
    act(() => {
      tokenStore.clear();
    });
    // 在挂消费者收敛为 failed 占位（不再 loading）
    expect(a.result.current).toEqual({ url: null, loading: false, failed: true });
    // 迟到成功结果：条目已不在缓存 → 丢弃（不建 objectURL、不把 failed 态覆盖回 url）
    await act(async () => {
      resolveFetch({
        ok: true,
        blob: () => Promise.resolve(new Blob(['late'], { type: 'image/png' })),
      });
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(create).not.toHaveBeenCalled();
    expect(revoke).not.toHaveBeenCalled();
    expect(a.result.current).toEqual({ url: null, loading: false, failed: true });
    a.unmount();
  });
});
