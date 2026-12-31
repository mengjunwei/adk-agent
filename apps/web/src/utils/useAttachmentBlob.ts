import { useEffect, useState } from 'react';

/**
 * /api/files/{id} 共享字节通道（item 282 A-3 / B-2）：附件预览、产物卡、工具卡
 * vision 缩略图、markdown `adk-attachment://<uuid>` 内联图共用同一套 Bearer
 * fetch + blob objectURL + 卸载/切换 revoke 逻辑（此前 MessageBubble 与
 * ArtifactCard 各写一份）。
 *
 * 鉴权：`/api/files/{id}` 需 Authorization: Bearer（token 仅在浏览器 tokenStore
 * ——沙盒无凭证、img/a 标签带不了头，故一律先 fetch 成 blob 再 createObjectURL）。
 */

/** 拉取附件字节（!ok 统一抛出：属主墙 403 / 不存在 404 / 能力缺席 4501 等由调用方
 *  落降级态）。下载胶囊路径同用（需要读响应头 Content-Disposition）。 */
export async function fetchFile(fileId: string): Promise<Response> {
  const { tokenStore } = await import('@/auth/tokenStore');
  const token = tokenStore.accessToken;
  const res = await fetch(`/api/files/${fileId}`, {
    headers: token ? { Authorization: `Bearer ${token}` } : undefined,
  });
  if (!res.ok) throw new Error(`GET /api/files/${fileId} → ${res.status}`);
  return res;
}

export interface AttachmentBlobState {
  /** blob objectURL（就绪前为 null） */
  url: string | null;
  /** 拉取中（无 fileId 时恒 false） */
  loading: boolean;
  /** 拉取失败（!ok / 网络异常；无 fileId 时恒 false） */
  failed: boolean;
}

interface BlobResult {
  fileId: string;
  url: string | null;
  failed: boolean;
}

/**
 * useAttachmentBlob：按 fileId 拉取附件并产出 blob objectURL（卸载/切 fileId 时
 * revoke 防泄漏）。
 * - `fileId` 缺席 → { url: null, loading: false, failed: false }（调用方回落纯
 *   展示，不发请求）；
 * - 结果按 fileId 键存：fileId 变化后在途旧结果不冒充新结果（派生 loading）；
 * - 失败静默（url null + failed true）——调用方各自落占位。
 */
export function useAttachmentBlob(fileId?: string): AttachmentBlobState {
  const [result, setResult] = useState<BlobResult | null>(null);
  useEffect(() => {
    if (!fileId) return;
    let alive = true;
    let objectUrl: string | null = null;
    void (async () => {
      try {
        const res = await fetchFile(fileId);
        const blob = await res.blob();
        if (!alive) return;
        objectUrl = URL.createObjectURL(blob);
        setResult({ fileId, url: objectUrl, failed: false });
      } catch {
        if (alive) setResult({ fileId, url: null, failed: true });
      }
    })();
    return () => {
      alive = false;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [fileId]);
  if (!fileId) return { url: null, loading: false, failed: false };
  if (result && result.fileId === fileId) {
    return { url: result.url, loading: false, failed: result.failed };
  }
  return { url: null, loading: true, failed: false };
}
