// 工具图标映射测试（toolIconName 纯派生 + ToolIcon 渲染 data-icon 断言）。
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ToolIcon, toolIconName } from '@/utils/toolIcon';

describe('toolIconName 语义映射', () => {
  it('我方 builtin 清单对号入座', () => {
    expect(toolIconName('shell')).toBe('terminal');
    expect(toolIconName('read_file')).toBe('eye');
    expect(toolIconName('glob_files')).toBe('search');
    expect(toolIconName('grep_files')).toBe('search');
    expect(toolIconName('write_file')).toBe('pen');
    expect(toolIconName('edit_file')).toBe('pen');
    expect(toolIconName('screenshot')).toBe('image');
    expect(toolIconName('ask_user')).toBe('bubble');
    expect(toolIconName('mcp_unknown_tool')).toBe('wrench');
    expect(toolIconName('')).toBe('wrench');
  });
  it('回放派生标签（「shell · cmd」形态）按首段归一', () => {
    expect(toolIconName('shell · cargo build')).toBe('terminal');
    expect(toolIconName('读取文件 · a.rs')).toBe('eye');
    expect(toolIconName('搜索 · TODO')).toBe('search');
  });
});

describe('ToolIcon 渲染', () => {
  it('单色 SVG：aria-hidden 装饰性 + data-icon 供断言', () => {
    const { getByTestId } = render(<ToolIcon tool="shell" />);
    const svg = getByTestId('tool-icon');
    expect(svg).toHaveAttribute('data-icon', 'terminal');
    expect(svg).toHaveAttribute('aria-hidden', 'true');
  });
});
