// ArtifactCard 渲染测试（审计 P2 + 后端联动批 4）：filename/mime/size 元信息、
// mime 分流图标、下载钮（fileId + blob objectURL——jsdom fetch mock）与旧形态
// 兜底（filename 缺席回落 objectKey 末段）。
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { tokenStore } from '@/auth/tokenStore';
import { ArtifactCard } from '@/components/ArtifactCard';
import type { ArtifactItem } from '@/state/chat';

const item: ArtifactItem = {
  kind: 'artifact',
  id: 'a-1',
  objectKey: 'uploads/t1/u1/report-final.png',
  digest: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('ArtifactCard 产物卡（批 4 完整形态）', () => {
  it('filename 优先展示 + mime/大小元信息 + 摘要短哈希（旧形态兜底 objectKey 末段）', () => {
    render(
      <ArtifactCard
        item={{
          ...item,
          filename: 'report-final.png',
          mime: 'image/png',
          size: 2048,
        }}
      />,
    );
    const name = screen.getByText('report-final.png');
    expect(name).toBeInTheDocument();
    // 批 4：filename 是显式字段（title=文件名；objectKey 只是存储坐标锚）
    expect(name).toHaveAttribute('title', 'report-final.png');
    const meta = screen.getByText(/产物已生成/);
    expect(meta).toHaveTextContent(/2\.0 KB/);
    expect(meta).toHaveTextContent(/摘要 a1b2c3d4e5f6/);
    // 无 fileId（夹具未带）不渲染下载钮
    expect(screen.queryByTestId('artifact-download')).not.toBeInTheDocument();
    // 兜底形态：filename 缺席回落 objectKey 末段
    render(<ArtifactCard item={{ ...item, id: 'a-2', filename: undefined }} />);
    expect(screen.getAllByText('report-final.png').length).toBeGreaterThan(0);
  });

  it('fileId 通道：fetch blob 后挂图片预览与下载钮（image mime 分流）', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) }),
    );
    render(
      <ArtifactCard
        item={{ ...item, filename: 'shot.png', mime: 'image/png', size: 9, fileId: 'file-7' }}
      />,
    );
    // blob objectURL 就绪后：图片预览 + 下载钮（jsdom createObjectURL 由环境提供）
    await waitFor(() => {
      expect(screen.getByTestId('artifact-download')).toBeInTheDocument();
    });
    expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
    const dl = screen.getByTestId('artifact-download');
    expect(dl).toHaveAttribute('download', 'shot.png');
  });

  it('图片预览点击开共享 ImageLightbox（不再 target=_blank）：ESC / 遮罩关闭 + 下载钮齐备', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) }),
    );
    render(
      <ArtifactCard
        item={{ ...item, filename: 'shot.png', mime: 'image/png', size: 9, fileId: 'file-7' }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
    });
    // 预览不再是新标签页链接
    const previewImg = screen.getByTestId('artifact-preview');
    expect(previewImg.closest('a')).toBeNull();
    expect(previewImg.className).toContain('max-h-[200px]');
    // 默认无 lightbox；点击预览打开
    expect(screen.queryByTestId('artifact-lightbox')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '放大预览 shot.png' }));
    const lightbox = screen.getByTestId('artifact-lightbox');
    const big = lightbox.querySelector('img');
    expect(big).toHaveAttribute('alt', 'shot.png');
    expect(big).toHaveAttribute('src', previewImg.getAttribute('src'));
    expect(big?.className).toContain('max-h-[85vh]');
    expect(big?.className).toContain('max-w-[85vw]');
    // lightbox 内下载钮（复用 blob objectURL `<a download>`）
    const dlInBox = screen.getByTestId('lightbox-download');
    expect(dlInBox).toHaveAttribute('download', 'shot.png');
    expect(dlInBox).toHaveAttribute('href', previewImg.getAttribute('src'));
    // 点下载钮不关闭 lightbox（stopPropagation）；preventDefault 拦住 jsdom 的
    // 真实导航告警（组件侧不 preventDefault——浏览器要发起下载）
    dlInBox.addEventListener('click', (e) => e.preventDefault(), { once: true });
    fireEvent.click(dlInBox);
    expect(screen.getByTestId('artifact-lightbox')).toBeInTheDocument();
    // ESC 关闭
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('artifact-lightbox')).not.toBeInTheDocument();
    // 再开 → 点遮罩关闭；卡面下载钮仍在
    fireEvent.click(screen.getByRole('button', { name: '放大预览 shot.png' }));
    fireEvent.click(screen.getByTestId('artifact-lightbox'));
    expect(screen.queryByTestId('artifact-lightbox')).not.toBeInTheDocument();
    expect(screen.getByTestId('artifact-download')).toHaveAttribute('download', 'shot.png');
  });

  it('非图片产物：无预览，下载钮在（fetch blob 通用通道）', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['text'], { type: 'text/markdown' })),
      }),
    );
    render(
      <ArtifactCard
        item={{
          ...item,
          filename: 'report.md',
          mime: 'text/markdown',
          size: 300,
          fileId: 'file-8',
        }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId('artifact-download')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('artifact-preview')).not.toBeInTheDocument();
  });

  it('compact 变体（item 282 A-4 产物条复用）：图标+文件名+下载钮，无预览/元信息/全卡外框', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['text'], { type: 'text/markdown' })),
      }),
    );
    render(
      <ArtifactCard
        item={{
          ...item,
          id: 'a-c',
          filename: 'notes.md',
          mime: 'text/markdown',
          size: 300,
          fileId: 'file-c',
        }}
        compact
      />,
    );
    const compact = screen.getByTestId('artifact-compact');
    expect(compact).toHaveTextContent('notes.md');
    expect(screen.queryByTestId('artifact-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('artifact-preview')).not.toBeInTheDocument();
    expect(screen.queryByText(/产物已生成/)).not.toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByTestId('artifact-compact-download')).toHaveAttribute(
        'download',
        'notes.md',
      );
    });
  });

  it('F3：大写 mime（IMAGE/PNG）图标判定与 isImage 同口径（小写归一）——图片图标 + 预览，不落代码图标', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['png'], { type: 'image/png' })),
      }),
    );
    const upper = {
      ...item,
      filename: 'UPPER.PNG',
      mime: 'IMAGE/PNG',
      size: 2048,
      fileId: 'file-up',
    };
    const { unmount } = render(<ArtifactCard item={{ ...upper, id: 'a-up' }} />);
    await waitFor(() => {
      expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
    });
    const full = screen.getByTestId('artifact-card');
    // 图片图标（山与太阳框）含 circle；代码图标特征 path（m10 12-2 2 2 2）不出现
    expect(full.querySelector('svg circle')).not.toBeNull();
    expect(full.querySelector('path[d="m10 12-2 2 2 2"]')).toBeNull();
    unmount();
    // compact 变体同口径
    render(<ArtifactCard item={{ ...upper, id: 'a-up-c' }} compact />);
    const compact = screen.getByTestId('artifact-compact');
    expect(compact.querySelector('svg circle')).not.toBeNull();
    expect(compact.querySelector('path[d="m10 12-2 2 2 2"]')).toBeNull();
  });

  it('F-1 原地清会话（refresh 被拒）：在挂全卡回落占位——预览/下载消失、DOM 不持 dead blob URL', async () => {
    tokenStore.save('token-a', 'refresh-a');
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        blob: () => Promise.resolve(new Blob(['png-bytes'], { type: 'image/png' })),
      }),
    );
    const { container } = render(
      <ArtifactCard
        item={{
          ...item,
          id: 'a-f1',
          filename: 'shot.png',
          mime: 'image/png',
          size: 9,
          fileId: 'file-f1',
        }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId('artifact-preview')).toBeInTheDocument();
    });
    const deadUrl = screen.getByTestId('artifact-preview').getAttribute('src') as string;
    expect(deadUrl).toContain('blob:');
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    // 原地清会话（不卸载组件、路由不重渲染）
    act(() => {
      tokenStore.clear();
    });
    // 缓存清空即 revoke；在挂全卡收敛为 failed：预览与下载钮消失，DOM 不再引用 dead URL
    expect(revoke).toHaveBeenCalledWith(deadUrl);
    expect(screen.queryByTestId('artifact-preview')).toBeNull();
    expect(screen.queryByTestId('artifact-download')).toBeNull();
    expect(container.querySelector(`img[src="${deadUrl}"]`)).toBeNull();
    // 卡片本体以纯展示形态保留（文件名仍可读），不破版
    expect(screen.getByTestId('artifact-card')).toBeInTheDocument();
    expect(screen.getByText('shot.png')).toBeInTheDocument();
  });
});
