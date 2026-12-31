// ImageLightbox 共享图片放大模态测试（item 282 A-2）：portal 到 body、ESC/遮罩
// 关闭、可选下载钮、testId 缺省与自定义。
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ImageLightbox } from '@/components/ImageLightbox';

describe('ImageLightbox 共享图片放大模态', () => {
  it('portal 到 body：img 85vh/85vw contain；点遮罩与 ESC 均关闭', () => {
    const onClose = vi.fn();
    render(<ImageLightbox url="blob:img-1" alt="截图.png" onClose={onClose} />);
    const box = screen.getByTestId('image-lightbox');
    expect(box.parentElement).toBe(document.body);
    const img = box.querySelector('img');
    expect(img).toHaveAttribute('src', 'blob:img-1');
    expect(img).toHaveAttribute('alt', '截图.png');
    expect(img?.className).toContain('max-h-[85vh]');
    expect(img?.className).toContain('max-w-[85vw]');
    expect(img?.className).toContain('object-contain');
    // 点图片自身不关闭（stopPropagation）
    fireEvent.click(img as HTMLImageElement);
    expect(onClose).not.toHaveBeenCalled();
    // 点遮罩关闭
    fireEvent.click(box);
    expect(onClose).toHaveBeenCalledTimes(1);
    // ESC 关闭
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(onClose).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it('自定义 testId + 下载钮（stopPropagation 不关模态）；缺省不挂下载钮', () => {
    const onClose = vi.fn();
    render(
      <ImageLightbox
        url="blob:img-2"
        alt="a.png"
        onClose={onClose}
        testId="artifact-lightbox"
        downloadName="a.png"
      />,
    );
    const box = screen.getByTestId('artifact-lightbox');
    const dl = screen.getByTestId('lightbox-download');
    expect(dl).toHaveAttribute('href', 'blob:img-2');
    expect(dl).toHaveAttribute('download', 'a.png');
    // preventDefault 拦住 jsdom 的真实导航告警（组件侧不拦——浏览器要发起下载）
    dl.addEventListener('click', (e) => e.preventDefault(), { once: true });
    fireEvent.click(dl);
    expect(onClose).not.toHaveBeenCalled();
    expect(box).toBeInTheDocument();
  });

  it('不传 downloadName 不出下载钮', () => {
    render(<ImageLightbox url="blob:img-3" alt="b.png" onClose={() => {}} />);
    expect(screen.queryByTestId('lightbox-download')).not.toBeInTheDocument();
  });
});
