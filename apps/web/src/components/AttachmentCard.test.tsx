// 附件卡单测（item 316 G7 F-3 / T-6）：网格图片懒加载门与缩略图、lightbox、
// 非图不预取、下载直出（downloadAttachmentFile）、失败回落、协作 Tag/来源会话
// 解析（contextSessionId 回落）、三档归属显示、compact/list 形态。
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AttachmentDto } from '@/api/types';
import {
  AttachmentCard,
  AttachmentDownloadButton,
  AttachmentOwnerTag,
} from '@/components/AttachmentCard';

function att(over: Partial<AttachmentDto> = {}): AttachmentDto {
  return {
    id: 'att-base-1',
    kind: 1,
    mime: 'image/png',
    size: BigInt(1234),
    filename: 'photo.png',
    digest: 'abc',
    createdAt: '2026-12-31T10:00:00Z',
    tenantId: 't-1',
    teamId: 'tm-1',
    sessionId: 's-1',
    sessionTitle: '画图会话',
    origin: 1,
    ownerUserId: 'u-1',
    contextSessionId: null,
    contextSessionTitle: null,
    ...over,
  };
}

function renderCard(ui: React.ReactElement) {
  return render(<MemoryRouter>{ui}</MemoryRouter>);
}

/** 捕获 a[download]：click 定义在 HTMLElement.prototype，fireEvent 不经它 */
function captureAnchorClicks(): HTMLAnchorElement[] {
  const anchors: HTMLAnchorElement[] = [];
  vi.spyOn(HTMLElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
    anchors.push(this);
  });
  return anchors;
}

/** 可控 IntersectionObserver 桩（jsdom 无原生实现） */
class MockIntersectionObserver {
  static instances: MockIntersectionObserver[] = [];
  observed: Element[] = [];
  root = null;
  rootMargin = '';
  thresholds: number[] = [];
  private readonly cb: IntersectionObserverCallback;
  constructor(cb: IntersectionObserverCallback) {
    this.cb = cb;
    MockIntersectionObserver.instances.push(this);
  }
  observe(el: Element): void {
    this.observed.push(el);
  }
  unobserve(): void {}
  disconnect(): void {}
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
  trigger(isIntersecting: boolean): void {
    this.cb(
      [{ isIntersecting } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
}

function blobResponse(): Response {
  return {
    ok: true,
    headers: new Headers({
      'content-disposition': `attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf`,
    }),
    blob: () => Promise.resolve(new Blob(['bytes'])),
  } as unknown as Response;
}

afterEach(() => {
  MockIntersectionObserver.instances = [];
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('AttachmentCard 网格形态（F-3 懒加载/缩略图/lightbox）', () => {
  it('图片卡进入视口（jsdom 无 IO——视为可见）拉字节渲染缩略图；点击开共享 lightbox', async () => {
    const fetchMock = vi.fn().mockResolvedValue(blobResponse());
    vi.stubGlobal('fetch', fetchMock);
    renderCard(
      <AttachmentCard
        att={att({ id: 'att-img-1', filename: '图一.png' })}
        view="grid"
        collab={false}
      />,
    );
    expect(fetchMock).toHaveBeenCalledWith('/api/files/att-img-1', { headers: undefined });
    const thumb = await screen.findByTestId('attachment-thumb');
    expect(thumb).toHaveAttribute('src', expect.stringContaining('blob:'));
    expect(screen.getByTestId('attachment-origin-tag')).toHaveTextContent('上传');
    expect(screen.getByTestId('attachment-owner-tag')).toHaveTextContent('我的');
    // 点击缩略图 → 共享 ImageLightbox（testId=attachment-lightbox）+ 下载钮
    fireEvent.click(screen.getByTestId('attachment-preview-thumb'));
    const box = await screen.findByTestId('attachment-lightbox');
    expect(box.parentElement).toBe(document.body);
    expect(screen.getByTestId('lightbox-download')).toHaveAttribute('download', '图一.png');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
  });

  it('非图卡不预取字节（挂载零 /api/files 请求）；点下载才 fetch 并以 Content-Disposition 命名', async () => {
    const anchors = captureAnchorClicks();
    const fetchMock = vi.fn().mockResolvedValue(blobResponse());
    vi.stubGlobal('fetch', fetchMock);
    renderCard(
      <AttachmentCard
        att={att({
          id: 'att-doc-1',
          kind: 2,
          mime: 'application/pdf',
          filename: '报告.pdf',
          origin: 2,
        })}
        view="grid"
      />,
    );
    expect(fetchMock).not.toHaveBeenCalled();
    expect(screen.getByTestId('attachment-thumb-fallback')).toBeInTheDocument();
    expect(screen.getByTestId('attachment-origin-tag')).toHaveTextContent('视觉产物');
    fireEvent.click(screen.getByTestId('attachment-download'));
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(fetchMock).toHaveBeenCalledWith('/api/files/att-doc-1', { headers: undefined });
    expect(anchors[0]?.download).toBe('报告.pdf');
  });

  it('useInView 懒加载门：有 IntersectionObserver 时未入视口不拉字节，命中后拉取', async () => {
    vi.stubGlobal('IntersectionObserver', MockIntersectionObserver);
    const fetchMock = vi.fn().mockResolvedValue(blobResponse());
    vi.stubGlobal('fetch', fetchMock);
    renderCard(<AttachmentCard att={att({ id: 'att-lazy-1' })} view="grid" />);
    expect(fetchMock).not.toHaveBeenCalled();
    expect(MockIntersectionObserver.instances).toHaveLength(1);
    const io = MockIntersectionObserver.instances[0]!;
    expect(io.observed).toHaveLength(1);
    act(() => io.trigger(false));
    expect(fetchMock).not.toHaveBeenCalled();
    act(() => io.trigger(true));
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith('/api/files/att-lazy-1', { headers: undefined }),
    );
    await screen.findByTestId('attachment-thumb');
  });

  it('非图卡在 IO 环境下不建观察器、不拉字节', () => {
    vi.stubGlobal('IntersectionObserver', MockIntersectionObserver);
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    renderCard(
      <AttachmentCard
        att={att({ id: 'att-zip-1', kind: 3, mime: 'application/zip', filename: 'a.zip' })}
        view="grid"
      />,
    );
    expect(MockIntersectionObserver.instances).toHaveLength(0);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('图片字节拉取失败：回落图标卡（不崩、不出缩略图）', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, headers: new Headers() }));
    renderCard(<AttachmentCard att={att({ id: 'att-fail-1' })} view="grid" />);
    expect(await screen.findByTestId('attachment-thumb-fallback')).toBeInTheDocument();
    expect(screen.queryByTestId('attachment-thumb')).not.toBeInTheDocument();
  });

  it('来源会话：绑定缺失时回落协作臂 contextSessionId 且可跳转；皆无显示未关联会话', () => {
    vi.stubGlobal('fetch', vi.fn());
    const { unmount } = renderCard(
      <AttachmentCard
        att={att({
          id: 'att-ctx-1',
          kind: 3,
          mime: 'application/octet-stream',
          filename: 'notes.md',
          sessionId: null,
          sessionTitle: null,
          contextSessionId: 's-ctx-9',
          contextSessionTitle: '协作会话',
          ownerUserId: 'u-2',
        })}
        view="grid"
        collab
      />,
    );
    expect(screen.getByTestId('attachment-collab-tag')).toHaveTextContent('协作可见');
    const link = screen.getByTestId('attachment-source-session');
    expect(link).toHaveAttribute('href', '/sessions/s-ctx-9');
    expect(link).toHaveTextContent('协作会话');
    unmount();

    renderCard(
      <AttachmentCard
        att={att({
          id: 'att-none-1',
          kind: 3,
          mime: 'application/octet-stream',
          filename: 'orphan.bin',
          sessionId: null,
          sessionTitle: null,
          contextSessionId: null,
          contextSessionTitle: null,
        })}
        view="grid"
      />,
    );
    expect(screen.getByTestId('attachment-source-none')).toHaveTextContent('未关联会话');
  });
});

describe('AttachmentCard 列表/紧凑形态与归属三档', () => {
  it('list 形态：协作/我的 Tag、来源 Tag、来源会话、归属团队/租户名（多档齐显）', () => {
    vi.stubGlobal('fetch', vi.fn());
    const ownership = {
      multiTeam: true,
      multiTenant: true,
      teamNameOf: (id: string | null | undefined) => (id === 'tm-1' ? '团队一' : '—'),
      tenantNameById: (id: string | null | undefined) => (id === 't-1' ? '租户一' : '—'),
    };
    renderCard(
      <AttachmentCard
        att={att({
          id: 'att-list-1',
          kind: 2,
          mime: 'application/pdf',
          filename: '规格.pdf',
          origin: 3,
          ownerUserId: 'u-2',
          teamId: 'tm-1',
          tenantId: 't-1',
        })}
        view="list"
        collab
        ownership={ownership}
      />,
    );
    expect(screen.getByTestId('attachment-filename')).toHaveTextContent('规格.pdf');
    expect(screen.getByTestId('attachment-collab-tag')).toHaveTextContent('协作可见');
    expect(screen.getByTestId('attachment-origin-tag')).toHaveTextContent('工作区产物');
    expect(screen.getByTestId('attachment-source-session')).toHaveAttribute(
      'href',
      '/sessions/s-1',
    );
    expect(screen.getByTestId('attachment-team-name')).toHaveTextContent('团队 团队一');
    expect(screen.getByTestId('attachment-tenant-name')).toHaveTextContent('租户 租户一');
    // 非图无预览按钮
    expect(screen.queryByTestId('attachment-preview')).not.toBeInTheDocument();
  });

  it('list 形态三档隐（单团队单租户）：不渲染团队/租户行', () => {
    vi.stubGlobal('fetch', vi.fn());
    const ownership = {
      multiTeam: false,
      multiTenant: false,
      teamNameOf: () => '—',
      tenantNameById: () => '—',
    };
    renderCard(
      <AttachmentCard
        att={att({ id: 'att-list-2', kind: 3, mime: 'application/zip', filename: 'a.zip' })}
        view="list"
        ownership={ownership}
      />,
    );
    expect(screen.queryByTestId('attachment-team-name')).not.toBeInTheDocument();
    expect(screen.queryByTestId('attachment-tenant-name')).not.toBeInTheDocument();
  });

  it('compact 形态：图标 + 文件名 + 归属 Tag + 下载钮（无删除/来源/预览）', () => {
    vi.stubGlobal('fetch', vi.fn());
    renderCard(
      <AttachmentCard
        att={att({
          id: 'att-compact-1',
          kind: 3,
          mime: 'application/zip',
          filename: 'bundle.zip',
          ownerUserId: 'u-2',
        })}
        view="compact"
        collab
      />,
    );
    const card = screen.getByTestId('attachment-card');
    expect(card).toHaveAttribute('data-view', 'compact');
    expect(screen.getByTestId('attachment-filename')).toHaveTextContent('bundle.zip');
    expect(screen.getByTestId('attachment-collab-tag')).toHaveTextContent('协作可见');
    expect(screen.getByTestId('attachment-download')).toBeInTheDocument();
    expect(screen.queryByTestId('attachment-delete')).not.toBeInTheDocument();
    expect(screen.queryByTestId('attachment-source-session')).not.toBeInTheDocument();
  });

  it('AttachmentOwnerTag：collab=false 显示「我的」', () => {
    render(<AttachmentOwnerTag collab={false} />);
    expect(screen.getByTestId('attachment-owner-tag')).toHaveTextContent('我的');
  });
});

describe('AttachmentDownloadButton 失败态', () => {
  it('下载失败落 data-failed，恢复后可重试成功', async () => {
    const anchors = captureAnchorClicks();
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce({ ok: false, status: 500, headers: new Headers() })
      .mockResolvedValueOnce(blobResponse());
    vi.stubGlobal('fetch', fetchMock);
    renderCard(<AttachmentDownloadButton att={{ id: 'att-dl-retry', filename: 'r.pdf' }} />);
    fireEvent.click(screen.getByTestId('attachment-download'));
    await waitFor(() =>
      expect(screen.getByTestId('attachment-download')).toHaveAttribute('data-failed', 'true'),
    );
    expect(anchors).toHaveLength(0);
    fireEvent.click(screen.getByTestId('attachment-download'));
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(screen.getByTestId('attachment-download')).not.toHaveAttribute('data-failed');
  });
});
