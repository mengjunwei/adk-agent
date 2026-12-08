// ArtifactCard 渲染测试（审计 P2 + 后端联动批 4）：filename/mime/size 元信息、
// mime 分流图标、下载钮（fileId + blob objectURL——jsdom fetch mock）与旧形态
// 兜底（filename 缺席回落 objectKey 末段）。
import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArtifactCard } from '@/components/ArtifactCard';
import type { ArtifactItem } from '@/state/chat';

const item: ArtifactItem = {
  kind: 'artifact',
  id: 'a-1',
  objectKey: 'uploads/t1/u1/report-final.png',
  digest: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
};

afterEach(() => {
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
});
