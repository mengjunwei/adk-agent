import { useState } from 'react';
import { ImageLightbox } from '@/components/ImageLightbox';
import { useAttachmentBlob } from '@/utils/useAttachmentBlob';
import type { ArtifactItem } from '@/state/chat';

/**
 * 产物卡（审计 P2 + 后端联动批 4 完整形态）：图标 + 文件名 + mime/大小元信息 +
 * 图片内联预览（fetch blob objectURL——`/api/files/{id}` 需 Bearer 头，img/a
 * 标签带不了）+ 下载链接（blob `<a download>`——当轮 objectURL 有效；回放路径
 * 同样可经 fileId fetch 重建）。下载/预览通道 = fileId 寻址（wire 事件扩展）；
 * 缺席（旧事件形态）回落纯展示卡。参照 ArtifactCard 形态（图片预览点击放大）。
 */

/** mime → 图标（文件语义分流：图片/代码/文本/PDF/zip/兜底附件盒）。
 * item 316 G7 F-3 起导出共享：附件库/会话抽屉的非图图标卡与产物卡同源。 */
export function ArtifactIcon({ mime }: { mime?: string }) {
  const m = mime ?? '';
  const common = {
    width: 14,
    height: 14,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 2,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    'aria-hidden': true,
  };
  // 图片判定与 ArtifactCard isImage 同口径：mime 大小写归一（F3）
  if (m.toLowerCase().startsWith('image/')) {
    // 图片：山与太阳框
    return (
      <svg {...common}>
        <rect x="3" y="3" width="18" height="18" rx="2" />
        <circle cx="8.5" cy="8.5" r="1.5" />
        <path d="m21 15-5-5L5 21" />
      </svg>
    );
  }
  if (m.includes('pdf') || m.includes('sheet') || m === 'application/zip') {
    // 文档：文件折角 + 行
    return (
      <svg {...common}>
        <path d="M14.5 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7.5L14.5 2z" />
        <path d="M14 2v6h6" />
        <path d="M9 13h6" />
        <path d="M9 17h6" />
      </svg>
    );
  }
  // 代码/文本/兜底：代码括号文件
  return (
    <svg {...common}>
      <path d="M14.5 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7.5L14.5 2z" />
      <path d="M14 2v6h6" />
      <path d="m10 12-2 2 2 2" />
      <path d="m14 12 2 2-2 2" />
    </svg>
  );
}

/** 字节数友好化（参照同款三档：B/KB/MB）。 */
function sizeText(size?: number): string | null {
  const s = Number(size ?? 0);
  if (!s) return null;
  if (s > 1048576) return `${(s / 1048576).toFixed(1)} MB`;
  if (s > 1024) return `${(s / 1024).toFixed(1)} KB`;
  return `${s} B`;
}

/** 产物展示名派生：显式 filename 优先；回放行（meta 只带工作区相对 path）回落
 *  objectKey/path 末段（item 282 A-4 产物条与完整卡共用同一出口）。 */
export function artifactFilename(item: ArtifactItem): string {
  return item.filename || item.objectKey.split('/').filter(Boolean).pop() || item.objectKey;
}

export function ArtifactCard(props: { item: ArtifactItem; compact?: boolean }) {
  const { item, compact } = props;
  const filename = artifactFilename(item);
  const shortDigest = item.digest.slice(0, 12);
  const isImage = (item.mime ?? '').toLowerCase().startsWith('image/');
  const hasFile = Boolean(item.fileId);
  // 图片预览 objectURL（共享通道 useAttachmentBlob：Bearer fetch → blob，卸载
  // revoke；下载链接同 objectURL——失败静默回落纯展示卡）
  const { url } = useAttachmentBlob(item.fileId);
  // 放大查看模态（item 282 A-2：共享 ImageLightbox——不再 target=_blank 开新标签）
  const [zoomed, setZoomed] = useState(false);
  // 紧凑变体（item 282 A-4：turn 产物条复用——图标 + 文件名 + 下载钮；无外框
  // 卡面/元信息/预览，图片缩略图由产物条 grid 承载，此处供非图产物与图片回落）
  if (compact) {
    return (
      <div
        className="flex max-w-[240px] min-w-0 items-center gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-bg)] px-2 py-1 text-xs [box-shadow:var(--shadow-sm)]"
        data-testid="artifact-compact"
        title={filename}
      >
        <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded bg-[var(--accent-dim)] text-[var(--accent)]">
          <ArtifactIcon mime={item.mime} />
        </span>
        <span className="min-w-0 flex-1 truncate font-semibold text-[var(--text-h)]">
          {filename}
        </span>
        {hasFile && url ? (
          <a
            href={url}
            download={filename}
            className="shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-1.5 py-0.5 text-[11px] text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
            data-testid="artifact-compact-download"
            title="下载产物"
          >
            下载
          </a>
        ) : null}
      </div>
    );
  }
  return (
    <div
      className="my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--accent)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)]"
      data-testid="artifact-card"
    >
      {/* 图片产物缩略图（item 282 A-2：点击开共享 lightbox 放大——不再新标签页；
          缩略图限高 ~200px 避免 320px 大图挤占消息流） */}
      {isImage && url ? (
        <button
          type="button"
          aria-label={`放大预览 ${filename}`}
          className="block w-full cursor-zoom-in border-0 border-b border-[var(--border)] p-0"
          onClick={() => setZoomed(true)}
        >
          <img
            src={url}
            alt={filename}
            className="max-h-[200px] w-full object-contain"
            data-testid="artifact-preview"
          />
        </button>
      ) : null}
      <div className="flex items-center gap-2.5 px-3.5 py-2">
        {/* 产物图标（mime 分流） */}
        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
          <ArtifactIcon mime={item.mime} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="truncate text-xs font-bold text-[var(--text-h)]" title={filename}>
            {filename}
          </div>
          <div className="text-[11px] text-[var(--muted)]" title={`摘要 ${item.digest}`}>
            产物已生成{sizeText(item.size) ? ` · ${sizeText(item.size)}` : ''} · 摘要 {shortDigest}…
          </div>
        </div>
        {/* 下载钮（fileId 通道——blob objectURL 就绪后挂 <a download>；未就绪/无
            fileId 不渲染不误导。当轮 objectURL 有效；回放路径 fetch 重建） */}
        {hasFile && url ? (
          <a
            href={url}
            download={filename}
            className="shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
            data-testid="artifact-download"
            title="下载产物"
          >
            下载
          </a>
        ) : null}
      </div>
      {zoomed && url ? (
        <ImageLightbox
          url={url}
          alt={filename}
          onClose={() => setZoomed(false)}
          testId="artifact-lightbox"
          downloadName={filename}
        />
      ) : null}
    </div>
  );
}
