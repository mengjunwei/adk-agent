import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { UsageBar, fmtCompact } from '@/components/UsageBar';

describe('UsageBar', () => {
  it('显示 k 缩写形态与百分比（用户裁定形态"50k/200k（25%）"）', () => {
    render(
      <UsageBar usage={{ used: 50_000, window: 200_000, breakdown: [] }} />,
    );
    expect(screen.getByText('50k/200k（25%）')).toBeInTheDocument();
    const bar = screen.getByRole('progressbar');
    expect(bar).toHaveAttribute('aria-valuenow', '25');
  });

  it('usage 为 null 时不渲染', () => {
    const { container } = render(<UsageBar usage={null} />);
    expect(container.querySelector('[role="progressbar"]')).toBeNull();
  });

  it('breakdown 缺席（undefined）只显总量条（旧会话/未测量降级）', () => {
    const { container } = render(
      <UsageBar usage={{ used: 4_300, window: 200_000 }} />,
    );
    expect(screen.getByText('4.3k/200k（2%）')).toBeInTheDocument();
    expect(container.querySelector('[data-testid="usage-breakdown"]')).toBeNull();
  });

  it('breakdown 空数组只显总量条（本 run 未测量形态）', () => {
    const { container } = render(
      <UsageBar usage={{ used: 1_000, window: 200_000, breakdown: [] }} />,
    );
    expect(container.querySelector('[data-testid="usage-breakdown"]')).toBeNull();
  });

  it('七桶分解渲染中文文案彩色分项行（字符占比，零桶不显示）', () => {
    render(
      <UsageBar
        usage={{
          used: 100_000,
          window: 200_000,
          breakdown: [
            { source: 'messages', chars: 42_000 },
            { source: 'mcp_tool_schemas', chars: 8_000 },
            { source: 'system_tool_schemas', chars: 6_000 },
            { source: 'skills', chars: 1_200 },
            { source: 'system_prompt', chars: 6_800 },
            { source: 'tool_prompt', chars: 1_000 },
            { source: 'meta_user_context', chars: 0 },
          ],
        }}
      />,
    );
    const row = screen.getByTestId('usage-breakdown');
    // 合计 65_000：messages 65%、system_prompt 10% 等（Math.round）
    expect(row.textContent).toContain('消息');
    expect(row.textContent).toContain('65%');
    expect(row.textContent).toContain('MCP 工具');
    expect(row.textContent).toContain('系统工具');
    expect(row.textContent).toContain('技能');
    expect(row.textContent).toContain('系统提示词');
    expect(row.textContent).toContain('工具提示词');
    // 零桶（meta_user_context 0 字符）过滤不显示；未知 source 归"其他"
    expect(row.textContent).not.toContain('其他');
  });

  it('未知 source 兜底归"其他"桶（前后端桶集漂移防御）', () => {
    render(
      <UsageBar
        usage={{
          used: 1_000,
          window: 200_000,
          breakdown: [
            { source: 'messages', chars: 900 },
            { source: 'future_bucket', chars: 100 },
          ],
        }}
      />,
    );
    const row = screen.getByTestId('usage-breakdown');
    expect(row.textContent).toContain('其他');
    expect(row.textContent).toContain('10%');
  });

  it('两个未知 source 同兜底文案"其他"互不挤占（key=source 稳定——label 相同行共存）', () => {
    render(
      <UsageBar
        usage={{
          used: 1_000,
          window: 200_000,
          breakdown: [
            { source: 'future_bucket_a', chars: 500 },
            { source: 'future_bucket_b', chars: 500 },
          ],
        }}
      />,
    );
    const row = screen.getByTestId('usage-breakdown');
    // 分项行 key 取后端稳定 source（非 label）：两个未知桶同文案"其他"各占一行
    // ——同 label 不同 source 不互踩（React key 唯一性由 source 承载）
    expect(row.children.length).toBe(2);
    expect(row.textContent).toContain('其他');
    expect(row.textContent).toContain('50%');
  });

  it('占比 round 各自取整、总和可不为 100%（现行为锁定：3 等分桶 33+33+33=99）', () => {
    render(
      <UsageBar
        usage={{
          used: 3_000,
          window: 200_000,
          breakdown: [
            { source: 'messages', chars: 1_000 },
            { source: 'skills', chars: 1_000 },
            { source: 'system_prompt', chars: 1_000 },
          ],
        }}
      />,
    );
    const row = screen.getByTestId('usage-breakdown');
    // 登记口径：Math.round((chars/total)*100) 逐桶取整，和可为 99/101——不为
    // 补齐 100 引入最大余数法（视觉占比条以 % 宽渲染，99 与 100 无感差异）
    expect(row.textContent).toContain('33%');
    const shares = row.textContent?.match(/33%/g) ?? [];
    expect(shares.length).toBe(3);
  });
});

describe('fmtCompact', () => {
  it('千/百万缩写一位小数且整数千无尾零（"62k/1000k"形态）', () => {
    expect(fmtCompact(4_300)).toBe('4.3k');
    expect(fmtCompact(62_000)).toBe('62k');
    expect(fmtCompact(1_000_000)).toBe('1m');
    expect(fmtCompact(1_000)).toBe('1k');
    expect(fmtCompact(999)).toBe('999');
  });
  it('一位小数进位守卫：999_950 级输入按已进位口径显 "1m"（不出现 "1000.0k"）', () => {
    expect(fmtCompact(999_949)).toBe('999.9k');
    expect(fmtCompact(999_950)).toBe('1m');
    expect(fmtCompact(999_999)).toBe('1m');
  });
});
