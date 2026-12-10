// 工具图标映射测试（toolIconName 纯派生 + ToolIcon 渲染 data-icon 断言）。
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ToolIcon, mcpSourceOf, toolIconName } from '@/utils/toolIcon';

describe('toolIconName 语义映射', () => {
  it('我方 builtin 清单对号入座', () => {
    expect(toolIconName('shell')).toBe('terminal');
    expect(toolIconName('read_file')).toBe('search');
    expect(toolIconName('glob_files')).toBe('search');
    expect(toolIconName('grep_files')).toBe('search');
    expect(toolIconName('write_file')).toBe('pen');
    expect(toolIconName('edit_file')).toBe('pen');
    expect(toolIconName('screenshot')).toBe('image');
    expect(toolIconName('ask_user')).toBe('bubble');
    expect(toolIconName('mcp_unknown_tool')).toBe('wrench');
    expect(toolIconName('')).toBe('wrench');
  });
  it('MCP 外接工具族：plug 专用图标 + 来源 slug 解析（审计 P3 #20）', () => {
    // crates/mcp NamedToolset 命名形态 mcp__{slug}__{tool}（naming_test 同源）
    expect(toolIconName('mcp__fs__read_file')).toBe('plug');
    expect(toolIconName('mcp__browser-01__list')).toBe('plug');
    // 前缀判定优先于名称语义（外接 read_file 非内置 read_file 的 search）
    expect(mcpSourceOf('mcp__fs__read_file')).toBe('fs');
    expect(mcpSourceOf('mcp__browser-01__list')).toBe('browser-01');
    // 派生标签形态与边界：非 mcp__ 前缀不误判
    expect(toolIconName('mcp__fs__read_file · a.rs')).toBe('plug');
    expect(mcpSourceOf('shell')).toBeNull();
    expect(mcpSourceOf('mcp__nosuffix')).toBeNull();
    expect(mcpSourceOf('')).toBeNull();
  });
  it('回放派生标签（「shell · cmd」形态）按首段归一', () => {
    expect(toolIconName('shell · cargo build')).toBe('terminal');
    expect(toolIconName('读取文件 · a.rs')).toBe('search');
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
