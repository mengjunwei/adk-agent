// ArtifactCard 渲染测试（审计 P2）：文件名 objectKey 末段派生 + 摘要短哈希展示。
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ArtifactCard } from '@/components/ArtifactCard';
import type { ArtifactItem } from '@/state/chat';

const item: ArtifactItem = {
  kind: 'artifact',
  id: 'a-1',
  objectKey: 'uploads/t1/u1/report-final.png',
  digest: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
};

describe('ArtifactCard 产物卡', () => {
  it('文件名取 objectKey 末段（悬浮看全 key），摘要短哈希 + 完整 digest 悬浮', () => {
    render(<ArtifactCard item={item} />);
    const name = screen.getByText('report-final.png');
    expect(name).toBeInTheDocument();
    expect(name).toHaveAttribute('title', 'uploads/t1/u1/report-final.png');
    const meta = screen.getByText(/产物已生成/);
    expect(meta).toHaveTextContent(/摘要 a1b2c3d4e5f6/);
    expect(meta).toHaveAttribute('title', `摘要 ${item.digest}`);
  });

  it('无路径分隔的裸 key 原样展示（末段派生兜底）', () => {
    render(<ArtifactCard item={{ ...item, objectKey: 'bare-key.bin' }} />);
    expect(screen.getByText('bare-key.bin')).toBeInTheDocument();
  });
});
