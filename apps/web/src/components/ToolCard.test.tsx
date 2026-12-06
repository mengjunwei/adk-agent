import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ToolCard } from '@/components/ToolCard';
import type { ToolCallItem } from '@/state/chat';

function item(overrides: Partial<ToolCallItem>): ToolCallItem {
  return {
    kind: 'tool',
    id: 't1',
    callId: 'c-1',
    tool: 'shell',
    status: 'ok',
    summary: '',
    ...overrides,
  };
}

describe('ToolCard 语义化', () => {
  it('running 态显示渐变执行动词（shell → 正在执行命令）', () => {
    render(<ToolCard item={item({ status: 'running' })} />);
    expect(screen.getByText('正在执行命令')).toBeInTheDocument();
    // 不再出现旧版 spinner 停留文案
    expect(screen.queryByText('执行中…')).not.toBeInTheDocument();
  });

  it('ok 态显示语义标题：shell 显示命令文本、read_file 显示路径', () => {
    const { rerender } = render(
      <ToolCard item={item({ args: '{"command":"cargo build"}' })} />,
    );
    expect(screen.getByText('执行命令 · cargo build')).toBeInTheDocument();
    rerender(
      <ToolCard
        item={item({ tool: 'read_file', args: '{"path":"src/main.rs"}' })}
      />,
    );
    expect(screen.getByText('读取文件 · src/main.rs')).toBeInTheDocument();
  });

  it('ok 态完成对勾、无 summary 块（成功静默）', () => {
    render(<ToolCard item={item({ status: 'ok' })} />);
    expect(screen.getByText('✓')).toBeInTheDocument();
    expect(screen.queryByText(/失败/)).not.toBeInTheDocument();
  });

  it('failed 态红显错误摘要（回放 summary 派生非空）', () => {
    render(<ToolCard item={item({ status: 'failed', summary: '命令返回非零' })} />);
    expect(screen.getByText('✕')).toBeInTheDocument();
    expect(screen.getByText('命令返回非零')).toBeInTheDocument();
  });

  it('unknown 孤儿终态：中性灰"结果未记录"，不渲染 running 标记', () => {
    // 回放层已把空名派生为可辨识标签（"文件操作 · a.rs"）——ToolCard 直接收派生标签
    render(
      <ToolCard item={item({ status: 'unknown', tool: '文件操作 · a.rs' })} />,
    );
    expect(screen.getByText('结果未记录')).toBeInTheDocument();
    expect(screen.getByText('文件操作 · a.rs')).toBeInTheDocument();
  });
});
