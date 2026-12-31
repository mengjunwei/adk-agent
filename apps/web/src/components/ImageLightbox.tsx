import { useEffect } from 'react';
import { createPortal } from 'react-dom';

/**
 * 共享图片放大查看模态（item 282 A-2）：用户贴图附件（MessageBubble）与产物卡
 * （ArtifactCard）共用——portal 到 body（虚拟滚动行容器带 transform，行内 fixed
 * 会被该 transform 劫持为定位上下文，必须逃逸出列表层）。点击遮罩 / 按 ESC 关闭；
 * 图片 contain 约束在 85vh / 85vw 内；可选右下角下载钮（复用当前 blob objectURL
 * 的 `<a download>`）。
 */
export function ImageLightbox(props: {
  url: string;
  alt: string;
  onClose(): void;
  /** 根节点 data-testid（MessageBubble 传 attachment-lightbox、产物卡传
   *  artifact-lightbox——既有测试锚点保持）；缺省 image-lightbox */
  testId?: string;
  /** 挂下载钮（`<a download>`）；缺省不挂（用户贴图气泡保持原轻量形态） */
  downloadName?: string;
}) {
  const { onClose } = props;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [onClose]);
  return createPortal(
    <div
      data-testid={props.testId ?? 'image-lightbox'}
      className="fixed inset-0 z-50 flex cursor-zoom-out items-center justify-center bg-black/75 p-6"
      onClick={onClose}
    >
      <img
        src={props.url}
        alt={props.alt}
        className="max-h-[85vh] max-w-[85vw] cursor-default rounded-[var(--radius)] object-contain shadow-[0_8px_40px_rgba(0,0,0,0.6)]"
        onClick={(e) => e.stopPropagation()}
      />
      {props.downloadName ? (
        <a
          href={props.url}
          download={props.downloadName}
          data-testid="lightbox-download"
          title={`下载 ${props.downloadName}`}
          onClick={(e) => e.stopPropagation()}
          className="absolute bottom-6 right-6 cursor-pointer rounded-[var(--radius-sm)] border border-white/30 bg-black/60 px-3 py-1 text-xs text-white transition-colors hover:border-white hover:bg-black/80"
        >
          下载
        </a>
      ) : null}
    </div>,
    document.body,
  );
}
