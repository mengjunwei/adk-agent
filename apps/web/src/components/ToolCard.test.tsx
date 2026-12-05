import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ToolCard } from '@/components/ToolCard';

describe('ToolCard', () => {
  it('running 态显示执行中', () => {
    render(
      <ToolCard
        item={{
          kind: 'tool',
          id: 't1',
          callId: 'c-1',
          tool: 'code_write',
          status: 'running',
          summary: '',
        }}
      />,
    );
    expect(screen.getByText(/code_write/)).toBeInTheDocument();
    expect(screen.getByText('执行中…')).toBeInTheDocument();
  });
  it('ok 态显示 summary，failed 态红色显示失败', () => {
    const { rerender } = render(
      <ToolCard
        item={{
          kind: 'tool',
          id: 't1',
          callId: 'c-1',
          tool: 'shell',
          status: 'ok',
          summary: '写入 3 个文件',
        }}
      />,
    );
    expect(screen.getByText('写入 3 个文件')).toBeInTheDocument();
    rerender(
      <ToolCard
        item={{
          kind: 'tool',
          id: 't1',
          callId: 'c-1',
          tool: 'shell',
          status: 'failed',
          summary: '命令返回非零',
        }}
      />,
    );
    expect(screen.getByText('失败')).toBeInTheDocument();
  });
});
