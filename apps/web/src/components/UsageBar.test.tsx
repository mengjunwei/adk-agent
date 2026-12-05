import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { UsageBar } from '@/components/UsageBar';

describe('UsageBar', () => {
  it('显示百分比与 token 计数', () => {
    render(<UsageBar usage={{ used: 50_000, window: 200_000 }} />);
    expect(screen.getByText('50,000 / 200,000')).toBeInTheDocument();
    const bar = screen.getByRole('progressbar');
    expect(bar).toHaveAttribute('aria-valuenow', '25');
  });
  it('usage 为 null 时不渲染', () => {
    const { container } = render(<UsageBar usage={null} />);
    expect(container.querySelector('[role="progressbar"]')).toBeNull();
  });
});
