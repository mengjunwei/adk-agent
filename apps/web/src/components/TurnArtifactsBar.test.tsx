// TurnArtifactsBar 渲染测试（item 282 A-4）：单产物不渲染、图片缩略图 grid +
// 非图 compact 卡、>4 张出 +N 溢出、点击缩略图开共享 ImageLightbox、fetch 失败/
// 无 fileId 回落 compact 卡。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArtifactCard } from '@/components/ArtifactCard';
import { TurnArtifactsBar } from '@/components/TurnArtifactsBar';
import type { ArtifactItem } from '@/state/chat';

afterEach(() => {
  vi.unstubAllGlobals();
});

function img(id: string, fileId?: string): ArtifactItem {
  return {
    kind: 'artifact',
    id,
    objectKey: '',
    digest: 'd'.repeat(64),
    filename: `${id}.png`,
    mime: 'image/png',
    size: 2048,
    ...(fileId ? { fileId } : {}),
  };
}

function md(id: string, fileId?: string): ArtifactItem {
  return {
    kind: 'artifact',
    id,
    objectKey: '',
    digest: 'd'.repeat(64),
    filename: `${id}.md`,
    mime: 'text/markdown',
    size: 300,
    ...(fileId ? { fileId } : {}),
  };
}

function stubFetch(ok = true) {
  vi.stubGlobal(
    'fetch',
    vi.fn().mockResolvedValue({
      ok,
      blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
    }),
  );
}

describe('TurnArtifactsBar 轮次产物条', () => {
  it('单产物（或空）不渲染产物条', () => {
    const { container } = render(<TurnArtifactsBar items={[img('a', 'f-a')]} />);
    expect(container).toBeEmptyDOMElement();
    render(<TurnArtifactsBar items={[]} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('图片缩略图 grid + 非图 compact 卡（复用 ArtifactCard compact；不渲染全卡）', async () => {
    stubFetch();
    render(<TurnArtifactsBar items={[img('a', 'f-a'), md('b', 'f-b'), md('c')]} />);
    expect(screen.getByTestId('turn-artifacts-bar')).toHaveAttribute('data-count', '3');
    expect(screen.getByTestId('turn-artifacts-label')).toHaveTextContent('本轮产物 · 3');
    await waitFor(() => {
      expect(screen.getByTestId('turn-artifacts-thumb')).toBeInTheDocument();
    });
    // 非图产物走 compact 卡（图标 + 文件名 + 下载）；无 fileId 的卡无下载钮
    const compacts = screen.getAllByTestId('artifact-compact');
    expect(compacts).toHaveLength(2);
    expect(compacts[0]).toHaveTextContent('b.md');
    expect(compacts[1]).toHaveTextContent('c.md');
    await waitFor(() => {
      expect(screen.getAllByTestId('artifact-compact-download')).toHaveLength(1);
    });
    expect(screen.getAllByTestId('artifact-compact-download')[0]).toHaveAttribute(
      'download',
      'b.md',
    );
    // 产物条内不出现完整产物卡（不复制数据层/不重复渲染）
    expect(screen.queryByTestId('artifact-card')).toBeNull();
  });

  it('多于 4 张图片：只出 4 个缩略图 + +N 溢出格', async () => {
    stubFetch();
    const items = [
      img('a', 'f-a'),
      img('b', 'f-b'),
      img('c', 'f-c'),
      img('d', 'f-d'),
      img('e', 'f-e'),
      img('f', 'f-f'),
    ];
    render(<TurnArtifactsBar items={items} />);
    await waitFor(() => {
      expect(screen.getAllByTestId('turn-artifacts-thumb')).toHaveLength(4);
    });
    expect(screen.getByTestId('turn-artifacts-overflow')).toHaveTextContent('+2');
    expect(screen.getByTestId('turn-artifacts-overflow')).toHaveAttribute(
      'title',
      '另有 2 张图片产物',
    );
  });

  it('O4 溢出格可交互：点击 +N 展开全部图片；原生 button 键盘可达；计数/顺序不破（item 318）', async () => {
    stubFetch();
    const items = [
      img('a', 'f-a'),
      img('b', 'f-b'),
      img('c', 'f-c'),
      img('d', 'f-d'),
      img('e', 'f-e'),
      img('f', 'f-f'),
    ];
    render(<TurnArtifactsBar items={items} />);
    await waitFor(() => {
      expect(screen.getAllByTestId('turn-artifacts-thumb')).toHaveLength(4);
    });
    // 溢出格 = 原生 button（Tab 可聚焦、Enter/Space 触发），accessible name 沿用既有 aria-label
    const overflow = screen.getByRole('button', { name: '另有 2 个产物' });
    expect(overflow).toBe(screen.getByTestId('turn-artifacts-overflow'));
    expect(overflow.tagName).toBe('BUTTON');
    expect(overflow).toHaveAttribute('type', 'button');
    expect(overflow).toBeEnabled();
    expect(overflow).toHaveTextContent('+2');
    expect(overflow).toHaveAttribute('title', '另有 2 张图片产物');
    // 点击展开：被折叠的 2 张图片全部铺开（无信息丢失），溢出格消失，计数字段不变
    fireEvent.click(overflow);
    await waitFor(() => {
      expect(screen.getAllByTestId('turn-artifacts-thumb')).toHaveLength(6);
    });
    expect(screen.queryByTestId('turn-artifacts-overflow')).toBeNull();
    expect(screen.getByTestId('turn-artifacts-bar')).toHaveAttribute('data-count', '6');
    expect(screen.getByTestId('turn-artifacts-label')).toHaveTextContent('本轮产物 · 6');
    // 展开后的 6 张缩略图按原序完整呈现
    const alts = screen
      .getAllByTestId('turn-artifacts-thumb')
      .map((b) => b.querySelector('img')?.getAttribute('alt'));
    expect(alts).toEqual(['a.png', 'b.png', 'c.png', 'd.png', 'e.png', 'f.png']);
  });

  it('点击缩略图开共享 ImageLightbox（点遮罩关闭 + 下载钮）', async () => {
    stubFetch();
    render(<TurnArtifactsBar items={[img('a', 'f-a'), md('b')]} />);
    await waitFor(() => {
      expect(screen.getByTestId('turn-artifacts-thumb')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('turn-artifacts-lightbox')).toBeNull();
    fireEvent.click(screen.getByTestId('turn-artifacts-thumb'));
    const lightbox = screen.getByTestId('turn-artifacts-lightbox');
    const big = lightbox.querySelector('img');
    expect(big).toHaveAttribute('alt', 'a.png');
    expect(big?.className).toContain('max-h-[85vh]');
    expect(big?.className).toContain('max-w-[85vw]');
    expect(screen.getByTestId('lightbox-download')).toHaveAttribute('download', 'a.png');
    fireEvent.click(lightbox);
    expect(screen.queryByTestId('turn-artifacts-lightbox')).toBeNull();
  });

  it('图片 fetch 失败/无 fileId 回落 compact 卡（不破版）', async () => {
    stubFetch(false);
    render(<TurnArtifactsBar items={[img('a', 'f-a'), img('b')]} />);
    await waitFor(() => {
      // 失败图回落 compact；无 fileId 图直接 compact
      expect(screen.getAllByTestId('artifact-compact')).toHaveLength(2);
    });
    expect(screen.queryByTestId('turn-artifacts-thumb')).toBeNull();
    expect(screen.getByTestId('turn-artifacts-bar')).toHaveAttribute('data-count', '2');
  });

  it('F4-e 边界：恰好 4 张图片 → 4 个缩略图、无溢出格', async () => {
    stubFetch();
    render(
      <TurnArtifactsBar
        items={[img('a', 'f-a'), img('b', 'f-b'), img('c', 'f-c'), img('d', 'f-d')]}
      />,
    );
    await waitFor(() => {
      expect(screen.getAllByTestId('turn-artifacts-thumb')).toHaveLength(4);
    });
    expect(screen.queryByTestId('turn-artifacts-overflow')).toBeNull();
    expect(screen.getByTestId('turn-artifacts-bar')).toHaveAttribute('data-count', '4');
  });

  it('F1 同 fileId 双消费（行内全卡 + 产物条缩略图）只发一次 GET、共用同一 blob URL（item 318）', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
    });
    vi.stubGlobal('fetch', fetchMock);
    const shared = img('a', 'f-shared');
    render(
      <>
        <ArtifactCard item={shared} />
        <TurnArtifactsBar items={[shared, img('b', 'f-other')]} />
      </>,
    );
    await waitFor(() => {
      expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
      expect(screen.getAllByTestId('turn-artifacts-thumb')).toHaveLength(2);
    });
    // f-shared 只请求一次（行内全卡与产物条缩略图共用 blob URL）；f-other 另一次
    const urls = fetchMock.mock.calls.map((c) => c[0]);
    expect(urls.filter((u) => u === '/api/files/f-shared')).toHaveLength(1);
    expect(urls.filter((u) => u === '/api/files/f-other')).toHaveLength(1);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    // 两处消费共用同一 blob URL
    const previewSrc = screen.getByTestId('artifact-preview').getAttribute('src');
    const thumbSrc = screen
      .getAllByTestId('turn-artifacts-thumb')[0]
      ?.querySelector('img')
      ?.getAttribute('src');
    expect(previewSrc).toBeTruthy();
    expect(thumbSrc).toBe(previewSrc);
  });

  it('O5 轻量 a11y：根节点 role=group + aria-label「本轮产物 · N」，溢出格 aria-label「另有 N 个产物」', async () => {
    stubFetch();
    render(
      <TurnArtifactsBar
        items={[
          img('a', 'f-a'),
          img('b', 'f-b'),
          img('c', 'f-c'),
          img('d', 'f-d'),
          img('e', 'f-e'),
          img('f', 'f-f'),
        ]}
      />,
    );
    // 根节点可经 role=group 的 accessible name 定位（含「本轮产物 · N」语义）
    const bar = screen.getByRole('group', { name: '本轮产物 · 6' });
    expect(bar).toBe(screen.getByTestId('turn-artifacts-bar'));
    expect(bar).toHaveAttribute('aria-label', '本轮产物 · 6');
    // 溢出格可读 aria（2 张被折叠进 +2）
    expect(screen.getByTestId('turn-artifacts-overflow')).toHaveAttribute(
      'aria-label',
      '另有 2 个产物',
    );
  });
});
