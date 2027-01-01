// 附件卡（item 316 G7 F-2/F-3）：库页网格视图 + 列表/紧凑形态（会话抽屉复用），
// 以及表格/卡片共用的动作小组件（下载/预览/删除/来源会话/来源 Tag/归属 Tag）。
//
// 数据面 = wire AttachmentDto（GET /api/attachments | /api/sessions/{id}/attachments）。
// 字节通道 = 既有 GET /api/files/{id}（Bearer）：图片缩略图经 useAttachmentBlob +
// useInView 懒加载门（进入视口才拉字节；非图永不预取，下载/预览点击时才取）；
// 预览放大复用共享 ImageLightbox（testId=attachment-lightbox）；下载复用
// utils/attachments.downloadAttachmentFile（与回放下载胶囊同一实现）。
import { useState } from 'react';
import { Link } from 'react-router';
import { Tag } from 'antd';
import type { AttachmentDto } from '@/api/types';
import type { OwnershipView } from '@/auth/ownershipView';
import { ArtifactIcon } from '@/components/ArtifactCard';
import { ImageLightbox } from '@/components/ImageLightbox';
import { downloadAttachmentFile, formatSize, isImageAttachment } from '@/utils/attachments';
import { formatTime } from '@/utils/format';
import { kindLabel, originLabel, sourceSessionOf } from '@/utils/attachmentView';
import { useAttachmentBlob } from '@/utils/useAttachmentBlob';
import { useInView } from '@/utils/useInView';

const ACTION_BTN =
  'shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] bg-transparent px-2 py-0.5 text-[11px] text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)] disabled:cursor-wait disabled:opacity-60';
const DANGER_BTN =
  'shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] bg-transparent px-2 py-0.5 text-[11px] text-[var(--muted)] transition-colors hover:border-[var(--error)] hover:text-[var(--error)]';

function originColor(origin: number | null | undefined): string {
  switch (origin) {
    case 1:
      return 'blue';
    case 2:
      return 'purple';
    case 3:
      return 'green';
    case 4:
      return 'cyan';
    default:
      return 'default';
  }
}

/** 来源类型 Tag（上传/视觉产物/工作区产物/框架产物/其他）。 */
export function AttachmentOriginTag({ att }: { att: Pick<AttachmentDto, 'origin'> }) {
  return (
    <Tag
      color={originColor(att.origin)}
      style={{ marginInlineEnd: 0 }}
      data-testid="attachment-origin-tag"
    >
      {originLabel(att.origin)}
    </Tag>
  );
}

/** 协作/归属 Tag（addendum §1.5）：ownerUserId !== me →「协作可见」；本人 →「我的」。 */
export function AttachmentOwnerTag({ collab }: { collab?: boolean }) {
  return collab ? (
    <Tag color="processing" style={{ marginInlineEnd: 0 }} data-testid="attachment-collab-tag">
      协作可见
    </Tag>
  ) : (
    <Tag style={{ marginInlineEnd: 0 }} data-testid="attachment-owner-tag">
      我的
    </Tag>
  );
}

/** 来源会话（addendum §1.5）：sessionId 优先，回落协作臂的 contextSessionId；
 * 皆无 →「未关联会话」。可跳转会话页（HashRouter Link）。 */
export function AttachmentSourceLink({ att }: { att: AttachmentDto }) {
  const src = sourceSessionOf(att);
  if (!src) {
    return (
      <span className="text-xs text-[var(--muted)]" data-testid="attachment-source-none">
        未关联会话
      </span>
    );
  }
  return (
    <Link
      to={`/sessions/${src.id}`}
      data-testid="attachment-source-session"
      title={`来源会话 ${src.title ?? src.id}`}
      className="text-xs text-[var(--accent)] underline-offset-2 hover:underline"
      onClick={(e) => e.stopPropagation()}
    >
      {src.title || '未命名会话'}
    </Link>
  );
}

/** 下载按钮：点击才拉字节（不预取）；失败可点击重试。 */
export function AttachmentDownloadButton({ att }: { att: Pick<AttachmentDto, 'id' | 'filename'> }) {
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const onDownload = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await downloadAttachmentFile(att.id);
      setFailed(false);
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };
  return (
    <button
      type="button"
      aria-label={`下载 ${att.filename}`}
      title={failed ? '下载失败，点击重试' : `下载 ${att.filename}`}
      data-testid="attachment-download"
      data-failed={failed || undefined}
      disabled={busy}
      onClick={(e) => {
        e.stopPropagation();
        void onDownload();
      }}
      className={ACTION_BTN}
    >
      {busy ? '下载中…' : failed ? '下载失败' : '下载'}
    </button>
  );
}

/** 预览加载遮罩：点预览才拉图片字节（不预取）；就绪后交共享 ImageLightbox。 */
function AttachmentPreviewOverlay({ att, onClose }: { att: AttachmentDto; onClose(): void }) {
  const { url, failed } = useAttachmentBlob(att.id);
  if (url) {
    return (
      <ImageLightbox
        url={url}
        alt={att.filename}
        onClose={onClose}
        testId="attachment-lightbox"
        downloadName={att.filename}
      />
    );
  }
  return (
    <div
      data-testid="attachment-preview-status"
      role="button"
      tabIndex={0}
      aria-label="关闭预览"
      className="fixed inset-0 z-50 flex cursor-pointer items-center justify-center bg-black/60 text-sm text-white"
      onClick={onClose}
      onKeyDown={(e) => {
        if (e.key === 'Escape' || e.key === 'Enter') onClose();
      }}
    >
      {failed ? '预览加载失败（点击关闭）' : '预览加载中…'}
    </div>
  );
}

/** 预览按钮（仅图片形态；非图不渲染——无服务端预览形态）：点击才拉字节。 */
export function AttachmentPreviewButton({ att }: { att: AttachmentDto }) {
  const [armed, setArmed] = useState(false);
  if (!isImageAttachment(att)) return null;
  return (
    <>
      <button
        type="button"
        data-testid="attachment-preview"
        className={ACTION_BTN}
        onClick={(e) => {
          e.stopPropagation();
          setArmed((v) => !v);
        }}
      >
        {armed ? '关闭预览' : '预览'}
      </button>
      {armed ? <AttachmentPreviewOverlay att={att} onClose={() => setArmed(false)} /> : null}
    </>
  );
}

/** 删除按钮（仅 onDelete 传入时渲染；确认/请求由页面承担）。 */
export function AttachmentDeleteButton({
  att,
  onDelete,
}: {
  att: AttachmentDto;
  onDelete?(att: AttachmentDto): void;
}) {
  if (!onDelete) return null;
  return (
    <button
      type="button"
      data-testid="attachment-delete"
      aria-label={`删除 ${att.filename}`}
      className={DANGER_BTN}
      onClick={(e) => {
        e.stopPropagation();
        onDelete(att);
      }}
    >
      删除
    </button>
  );
}

/** 网格卡缩略图：图片经 useInView 懒加载门（进入视口才把 fileId 交给
 * useAttachmentBlob 拉字节）；非图完全不预取，仅图标卡。加载失败回落图标卡。 */
function GridThumb({ att, lazy }: { att: AttachmentDto; lazy: boolean }) {
  const isImage = isImageAttachment(att);
  const { ref, inView } = useInView<HTMLDivElement>({ enabled: lazy && isImage });
  // 非图不预取；图片未入视口不预取（fileId=undefined 时 useAttachmentBlob 不发请求）
  const { url, loading, failed } = useAttachmentBlob(isImage && inView ? att.id : undefined);
  const [zoomed, setZoomed] = useState(false);
  return (
    <div
      ref={ref}
      data-testid="attachment-thumb-area"
      className="relative flex h-[120px] shrink-0 items-center justify-center overflow-hidden border-b border-[var(--border)] bg-[var(--tool-bg)]"
    >
      {isImage && url ? (
        <button
          type="button"
          aria-label={`放大预览 ${att.filename}`}
          data-testid="attachment-preview-thumb"
          className="block h-full w-full cursor-zoom-in border-0 bg-transparent p-0"
          onClick={() => setZoomed(true)}
        >
          <img
            src={url}
            alt={att.filename}
            data-testid="attachment-thumb"
            className="h-full w-full object-cover"
          />
        </button>
      ) : isImage && loading ? (
        <div
          data-testid="attachment-thumb-skeleton"
          className="h-full w-full animate-pulse bg-[var(--hover)]"
        />
      ) : (
        <span
          data-testid="attachment-thumb-fallback"
          title={failed ? '预览加载失败' : undefined}
          className="flex h-11 w-11 items-center justify-center rounded-xl bg-[var(--accent-dim)] text-[var(--accent)]"
        >
          <ArtifactIcon mime={att.mime} />
        </span>
      )}
      {zoomed && url ? (
        <ImageLightbox
          url={url}
          alt={att.filename}
          onClose={() => setZoomed(false)}
          testId="attachment-lightbox"
          downloadName={att.filename}
        />
      ) : null}
    </div>
  );
}

export type AttachmentCardView = 'grid' | 'list' | 'compact';

export interface AttachmentCardProps {
  att: AttachmentDto;
  /** grid=库页网格卡；list=横向列表行（会话抽屉）；compact=单行紧凑 */
  view?: AttachmentCardView;
  /** 协作可见（ownerUserId !== me）——true「协作可见」Tag，缺省 false「我的」 */
  collab?: boolean;
  /** 归属视图（三档显隐 + join）；传入时 list/grid 展示团队/租户名（'—' 口径同源） */
  ownership?: Pick<OwnershipView, 'multiTeam' | 'multiTenant' | 'teamNameOf' | 'tenantNameById'>;
  onDelete?(att: AttachmentDto): void;
  /** 网格图片懒加载门（缺省 true）；false = 立即拉取（测试/紧凑场景） */
  lazy?: boolean;
}

/**
 * 附件卡三形态（grid / list / compact）：图标或缩略图 + 文件名 + 来源/归属 Tag +
 * 来源会话 + 下载/预览/删除动作。归属判定（collab）由调用方按 me.user.id 传入。
 */
export function AttachmentCard(props: AttachmentCardProps) {
  const { att, view = 'grid', collab = false, ownership, onDelete, lazy = true } = props;

  if (view === 'compact') {
    return (
      <div
        data-testid="attachment-card"
        data-view="compact"
        data-attachment-id={att.id}
        className="flex max-w-full min-w-0 items-center gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-bg)] px-2 py-1 text-xs"
      >
        <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded bg-[var(--accent-dim)] text-[var(--accent)]">
          <ArtifactIcon mime={att.mime} />
        </span>
        <span
          className="min-w-0 flex-1 truncate font-semibold text-[var(--text-h)]"
          title={att.filename}
          data-testid="attachment-filename"
        >
          {att.filename}
        </span>
        <AttachmentOwnerTag collab={collab} />
        <AttachmentDownloadButton att={att} />
      </div>
    );
  }

  if (view === 'list') {
    return (
      <div
        data-testid="attachment-card"
        data-view="list"
        data-attachment-id={att.id}
        className="flex items-center gap-2.5 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2"
      >
        <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
          <ArtifactIcon mime={att.mime} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            <span
              className="min-w-0 truncate text-xs font-semibold text-[var(--text-h)]"
              title={att.filename}
              data-testid="attachment-filename"
            >
              {att.filename}
            </span>
            <AttachmentOwnerTag collab={collab} />
          </div>
          <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--muted)]">
            <span>{kindLabel(att.kind)}</span>
            <span>·</span>
            <span>{formatSize(Number(att.size))}</span>
            <span>·</span>
            <span>{formatTime(att.createdAt)}</span>
          </div>
          <div className="mt-1 flex min-w-0 flex-wrap items-center gap-1.5 text-[11px] text-[var(--muted)]">
            <AttachmentOriginTag att={att} />
            <AttachmentSourceLink att={att} />
            {ownership?.multiTeam ? (
              <span data-testid="attachment-team-name">
                团队 {ownership.teamNameOf(att.teamId)}
              </span>
            ) : null}
            {ownership?.multiTenant ? (
              <span data-testid="attachment-tenant-name">
                租户 {ownership.tenantNameById(att.tenantId)}
              </span>
            ) : null}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <AttachmentPreviewButton att={att} />
          <AttachmentDownloadButton att={att} />
          <AttachmentDeleteButton att={att} onDelete={onDelete} />
        </div>
      </div>
    );
  }

  return (
    <div
      data-testid="attachment-card"
      data-view="grid"
      data-attachment-id={att.id}
      className="flex flex-col overflow-hidden rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] text-sm transition-colors hover:border-[var(--border-hover)]"
    >
      <GridThumb att={att} lazy={lazy} />
      <div className="flex min-w-0 flex-1 flex-col gap-1.5 px-3 py-2.5">
        <div className="flex min-w-0 items-center gap-1.5">
          <span
            className="min-w-0 flex-1 truncate text-xs font-semibold text-[var(--text-h)]"
            title={att.filename}
            data-testid="attachment-filename"
          >
            {att.filename}
          </span>
          <AttachmentOwnerTag collab={collab} />
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--muted)]">
          <span>{formatSize(Number(att.size))}</span>
          <span>·</span>
          <span>{formatTime(att.createdAt)}</span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--muted)]">
          <AttachmentOriginTag att={att} />
          <span>{kindLabel(att.kind)}</span>
        </div>
        {ownership?.multiTeam || ownership?.multiTenant ? (
          <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--muted)]">
            {ownership.multiTeam ? (
              <span data-testid="attachment-team-name">
                团队 {ownership.teamNameOf(att.teamId)}
              </span>
            ) : null}
            {ownership.multiTenant ? (
              <span data-testid="attachment-tenant-name">
                租户 {ownership.tenantNameById(att.tenantId)}
              </span>
            ) : null}
          </div>
        ) : null}
        <div className="flex min-w-0 items-center gap-1 text-[11px] text-[var(--muted)]">
          <span className="shrink-0">来源</span>
          <span className="min-w-0 truncate">
            <AttachmentSourceLink att={att} />
          </span>
        </div>
        <div className="mt-auto flex flex-wrap items-center gap-1.5 pt-1">
          <AttachmentPreviewButton att={att} />
          <AttachmentDownloadButton att={att} />
          <AttachmentDeleteButton att={att} onDelete={onDelete} />
        </div>
      </div>
    </div>
  );
}
