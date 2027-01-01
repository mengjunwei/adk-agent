import { useEffect, useState } from 'react';
import { tokenStore } from '@/auth/tokenStore';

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
  loading: boolean;
  failed: boolean;
}

/**
 * 模块级共享缓存（item 318 F1：同一 fileId 同时挂载只发一次 GET /api/files/{id}，
 * 多个消费方——行内产物卡全卡与产物条缩略图/compact——共用同一 blob objectURL）。
 *
 * 生命周期（写清楚，改前先读）：
 * - 条目按 fileId 键存于 `blobCache`，首个消费者 acquire 时创建并起一次拉取；
 *   并发 in-flight 去重：`pending` 非空时后续 acquire 只加引用计数，不再发请求；
 * - 引用计数回收：每个挂载的 useAttachmentBlob 持一份引用（切 fileId / 卸载即
 *   release）；refs 归零（最后一个消费者离开）才从 `blobCache` 移除并 revoke
 *   objectURL——一处卸载不会把另一处仍在用的 URL revoke 掉；refs 归零时在途请求
 *   的迟到结果按「条目已不在缓存」丢弃，不泄漏 URL；
 * - 失败共享与重试：拉取失败把条目置 failed 并通知全部在挂消费者（并发挂载的两处
 *   只对应一次失败请求，不各自重试）；失败后**新的消费者** acquire 到 failed 且
 *   无在途请求的条目时触发一次重试，在挂消费者共享重试结果（重试期间 failed 保持
 *   true 直到成功，消费方的回落态不抖动、不因回落重挂而循环重拉）；全部消费者
 *   释放后条目移除，下次挂载自然重新拉取；
 * - 登出 / 切换用户：tokenStore.clear()（登出、refresh 被拒、替换会话）通知本模块
 *   整体清空缓存并 revoke 全部 objectURL（见 `clearAttachmentBlobCache`），上一
 *   用户的 blob URL 不会留给下一用户；清空前先通知在挂消费者把状态收敛为
 *   failed 占位（url null），原地清会话（refresh 被拒）不再留下持死链的消费者；
 *   token 轮换（refresh 成功 save）不清缓存（同一用户，已就绪 objectURL 继续
 *   有效）。
 */
interface BlobEntry {
  fileId: string;
  url: string | null;
  loading: boolean;
  failed: boolean;
  refs: number;
  /** 在途拉取（并发去重 + 重试判定）；settle 后置 null */
  pending: Promise<void> | null;
  listeners: Set<() => void>;
}

const blobCache = new Map<string, BlobEntry>();

function notifyEntry(entry: BlobEntry): void {
  for (const listener of [...entry.listeners]) listener();
}

/** 起一次拉取（调用方保证 `pending` 为空）。成功 → objectURL 就绪并通知；失败 →
 *  failed 并通知（`loading` 在 settle 回调里统一归零）。 */
function startLoad(entry: BlobEntry): void {
  if (entry.pending) return;
  entry.loading = true;
  const pending = (async () => {
    try {
      const res = await fetchFile(entry.fileId);
      const blob = await res.blob();
      // 条目已被清空（登出 / 全部释放）：丢弃结果，不建 objectURL
      if (blobCache.get(entry.fileId) !== entry) return;
      entry.url = URL.createObjectURL(blob);
      entry.failed = false;
    } catch {
      if (blobCache.get(entry.fileId) !== entry) return;
      entry.failed = true;
    }
  })();
  entry.pending = pending;
  // 重试开始时在挂消费者（failed 保持 true）无需看到 loading 变化；首次拉取时新
  // 消费者尚未挂上监听（acquire 后立即 sync），此处通知只覆盖既有监听者。
  notifyEntry(entry);
  void pending.then(() => {
    if (entry.pending !== pending) return;
    entry.pending = null;
    entry.loading = false;
    if (blobCache.get(entry.fileId) === entry) notifyEntry(entry);
  });
}

function acquireEntry(fileId: string): BlobEntry {
  let entry = blobCache.get(fileId);
  if (!entry) {
    entry = {
      fileId,
      url: null,
      loading: false,
      failed: false,
      refs: 0,
      pending: null,
      listeners: new Set(),
    };
    blobCache.set(fileId, entry);
  }
  entry.refs += 1;
  // 无 URL 且无在途请求：首次消费起拉取；上次失败后的新消费（重试）再起一次
  if (!entry.url && !entry.pending) startLoad(entry);
  return entry;
}

function releaseEntry(entry: BlobEntry): void {
  entry.refs -= 1;
  if (entry.refs > 0) return;
  if (blobCache.get(entry.fileId) === entry) blobCache.delete(entry.fileId);
  entry.listeners.clear();
  if (entry.url) {
    URL.revokeObjectURL(entry.url);
    entry.url = null;
  }
}

/**
 * 清空共享缓存（登出 / 切换用户 / 凭据被拒）：revoke 全部已就绪 objectURL 并移除
 * 条目，在途拉取的迟到结果因条目不在缓存而丢弃。
 * 在挂消费者先被通知收敛为 failed 占位（url 置空 + failed=true，不再持 revoked
 * blob URL）——原地清会话（refresh 被拒、RequireAuth 不重渲染）时消费方自动回落
 * 占位而非死图；不自动重拉（重新挂载 / 切 fileId 时按新会话重新拉取），其后续卸载
 * 调用 release 对已移除条目是幂等空操作（不会二次 revoke）。由 tokenStore.clear()
 * 经订阅触发（item 318 F-1）。
 */
export function clearAttachmentBlobCache(): void {
  const entries = [...blobCache.values()];
  blobCache.clear();
  for (const entry of entries) {
    const hadUrl = entry.url;
    entry.url = null;
    entry.loading = false;
    entry.failed = true;
    entry.pending = null;
    entry.refs = 0;
    // 先通知在挂监听者（读到 url=null / failed=true 并写回 hook 状态），再清监听
    notifyEntry(entry);
    entry.listeners.clear();
    if (hadUrl) URL.revokeObjectURL(hadUrl);
  }
}

tokenStore.onSessionCleared(clearAttachmentBlobCache);

/**
 * useAttachmentBlob：按 fileId 经共享缓存产出 blob objectURL（返回契约不变：
 * { url, loading, failed }）。
 * - `fileId` 缺席 → { url: null, loading: false, failed: false }（调用方回落纯
 *   展示，不发请求）；
 * - 同 fileId 的多个挂载消费者共享一次 GET 与同一个 objectURL（引用计数回收）；
 * - 结果按 fileId 键存：fileId 变化后在途旧结果不冒充新结果（派生 loading）；
 * - 失败静默（url null + failed true）——调用方各自落占位。
 */
export function useAttachmentBlob(fileId?: string): AttachmentBlobState {
  const [result, setResult] = useState<BlobResult | null>(null);
  useEffect(() => {
    if (!fileId) return;
    const entry = acquireEntry(fileId);
    const sync = () => {
      setResult({ fileId, url: entry.url, loading: entry.loading, failed: entry.failed });
    };
    entry.listeners.add(sync);
    sync();
    return () => {
      entry.listeners.delete(sync);
      releaseEntry(entry);
    };
  }, [fileId]);
  if (!fileId) return { url: null, loading: false, failed: false };
  if (result && result.fileId === fileId) {
    return { url: result.url, loading: result.loading, failed: result.failed };
  }
  return { url: null, loading: true, failed: false };
}
