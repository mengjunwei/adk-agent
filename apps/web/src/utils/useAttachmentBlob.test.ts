// 共享字节通道 useAttachmentBlob（item 282 A-3）：Bearer fetch /api/files/{id} →
// blob objectURL → 卸载/切换 revoke；无 fileId 不发请求；失败静默落 failed。
import { renderHook, waitFor } from '@testing-library/react';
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
