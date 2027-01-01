import { useState } from 'react';
import { ArtifactCard, artifactFilename } from '@/components/ArtifactCard';
import { ImageLightbox } from '@/components/ImageLightbox';
import { useAttachmentBlob } from '@/utils/useAttachmentBlob';
import type { ArtifactItem } from '@/state/chat';

/**
 * 轮次产物条（item 282 A-4；设计书 §2.4 line 135）：一个 assistant turn 产出
 * ≥2 个产物时，在该 turn 末尾（最终正文之后）聚合展示该 turn 的全部产物。
 * 轻量布局组件——数据层沿用既有 ArtifactItem（实时 ArtifactCreated / 回放
 * ARTIFACT 行同形），不新增 fetch / 数据层 / 端点：
 * - 图片产物 → 紧凑缩略图 grid（复用 useAttachmentBlob 取 blob objectURL；
 *   多于 4 张出 +N 溢出格；点击开共享 ImageLightbox 放大）；
 * - 非图产物（md/pdf/文本/代码…）→ ArtifactCard compact 变体（图标+文件名+
 *   下载钮）。
 * 单产物 turn 不渲染（行内产物卡已恒显，避免重复）；≥2 时条只是聚合索引，
 * 行内产物卡照旧恒显（P1）。缩略图/卡片均固定高度——虚拟化行高量测稳定。
 */

/** 图片缩略图上限（超出折成 +N 溢出格，紧凑条不无限扩张）。 */
const MAX_IMAGE_THUMBS = 4;

function isImageArtifact(item: ArtifactItem): boolean {
  return (item.mime ?? '').toLowerCase().startsWith('image/');
}

/** 单张图片产物缩略图（固定 56px 方框）：blob 就绪后渲染图 + 点击开 lightbox；
 *  拉取失败回落 compact 卡（不破版、不误导）。 */
function ArtifactThumb({ item }: { item: ArtifactItem }) {
  const { url, failed } = useAttachmentBlob(item.fileId);
  const [zoomed, setZoomed] = useState(false);
  const filename = artifactFilename(item);
  if (!item.fileId || failed) return <ArtifactCard item={item} compact />;
  if (!url)
    return (
      <span
        aria-hidden="true"
        className="block h-14 w-14 shrink-0 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)]"
        data-testid="turn-artifacts-thumb-loading"
      />
    );
  return (
    <>
      <button
        type="button"
        aria-label={`放大预览 ${filename}`}
        title={filename}
        className="block h-14 w-14 shrink-0 cursor-zoom-in overflow-hidden rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] p-0"
        data-testid="turn-artifacts-thumb"
        onClick={() => setZoomed(true)}
      >
        <img src={url} alt={filename} className="h-full w-full object-cover" />
      </button>
      {zoomed ? (
        <ImageLightbox
          url={url}
          alt={filename}
          onClose={() => setZoomed(false)}
          testId="turn-artifacts-lightbox"
          downloadName={filename}
        />
      ) : null}
    </>
  );
}

export function TurnArtifactsBar(props: { items: ArtifactItem[] }) {
  const { items } = props;
  if (items.length < 2) return null;
  // 有 fileId 的图片进缩略图 grid；其余（非图产物、无 fileId 的旧形态图片）走
  // compact 卡（无字节通道不假装有预览）
  const images = items.filter((it) => isImageArtifact(it) && it.fileId);
  const others = items.filter((it) => !(isImageArtifact(it) && it.fileId));
  const shown = images.slice(0, MAX_IMAGE_THUMBS);
  const overflow = images.length - shown.length;
  return (
    <div
      role="group"
      aria-label={`本轮产物 · ${items.length}`}
      className="flex flex-col gap-1.5 rounded-[var(--radius)] border border-[var(--border)]/70 bg-[var(--tool-inset-bg)] px-3 py-2"
      data-testid="turn-artifacts-bar"
      data-count={items.length}
    >
      <div className="text-[11px] text-[var(--muted)]" data-testid="turn-artifacts-label">
        本轮产物 · {items.length}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {shown.map((it) => (
          <ArtifactThumb key={it.id} item={it} />
        ))}
        {overflow > 0 ? (
          <span
            className="flex h-14 w-14 shrink-0 items-center justify-center rounded-[var(--radius-sm)] border border-dashed border-[var(--border)] text-xs font-semibold text-[var(--muted)]"
            data-testid="turn-artifacts-overflow"
            aria-label={`另有 ${overflow} 个产物`}
            title={`另有 ${overflow} 张图片产物`}
          >
            +{overflow}
          </span>
        ) : null}
        {others.map((it) => (
          <ArtifactCard key={it.id} item={it} compact />
        ))}
      </div>
    </div>
  );
}
