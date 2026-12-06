// 工具展示/分组语义纯函数测试（语义统计句/分桶/标题派生/活动行/文件清单逐函数覆盖）。
import { describe, expect, it } from 'vitest';
import {
  activeGroupItem,
  allSettled,
  changeGroupFiles,
  classifyTool,
  failedCount,
  isGroupableTool,
  isNoiseTool,
  runningLabel,
  toolStatsText,
  toolTitle,
  truncateMid,
} from '@/utils/toolDisplay';

function tool(
  id: string,
  name: string,
  status: 'running' | 'ok' | 'failed' | 'unknown' = 'ok',
  args?: object,
) {
  return {
    kind: 'tool' as const,
    id,
    callId: id,
    tool: name,
    status,
    summary: '',
    args: args ? JSON.stringify(args) : undefined,
  };
}

describe('classifyTool 分桶', () => {
  it('我方 builtin 清单对号入座：explore/run/change/other', () => {
    expect(classifyTool('read_file')).toBe('explore');
    expect(classifyTool('glob_files')).toBe('explore');
    expect(classifyTool('grep_files')).toBe('explore');
    expect(classifyTool('shell')).toBe('run');
    expect(classifyTool('write_file')).toBe('change');
    expect(classifyTool('edit_file')).toBe('change');
    expect(classifyTool('screenshot')).toBe('other');
    expect(classifyTool('ask_user')).toBe('other');
    expect(classifyTool('mcp_unknown_tool')).toBe('other');
  });
});

describe('isNoiseTool 噪声过滤面', () => {
  it('env_probe / get_context_remaining 过滤，业务工具放行', () => {
    expect(isNoiseTool('env_probe')).toBe(true);
    expect(isNoiseTool('get_context_remaining')).toBe(true);
    expect(isNoiseTool('shell')).toBe(false);
    expect(isNoiseTool('read_file')).toBe(false);
    expect(isNoiseTool('ask_user')).toBe(false);
  });
});

describe('isGroupableTool 分组边界', () => {
  it('ask_user / screenshot 独立展示不入组；业务工具入组；非工具项不入组', () => {
    expect(isGroupableTool(tool('1', 'ask_user'))).toBe(false);
    expect(isGroupableTool(tool('2', 'screenshot'))).toBe(false);
    expect(isGroupableTool(tool('3', 'shell'))).toBe(true);
    expect(isGroupableTool(tool('4', 'read_file'))).toBe(true);
    expect(isGroupableTool({ kind: 'message', id: 'm', role: 'user', text: 'x' } as never)).toBe(
      false,
    );
  });
});

describe('toolTitle 语义标题', () => {
  it('shell 显示命令文本（截断），文件类显示 path', () => {
    expect(toolTitle('shell', JSON.stringify({ command: 'cargo build --release' }))).toBe(
      '执行命令 · cargo build --release',
    );
    expect(toolTitle('read_file', JSON.stringify({ path: 'src/main.rs' }))).toBe(
      '读取文件 · src/main.rs',
    );
    expect(toolTitle('write_file', JSON.stringify({ path: 'a/b.txt' }))).toBe('写入文件 · a/b.txt');
    expect(toolTitle('edit_file', JSON.stringify({ path: 'a/b.txt' }))).toBe('编辑文件 · a/b.txt');
    expect(toolTitle('glob_files', JSON.stringify({ glob: '**/*.ts' }))).toBe('查找文件 · **/*.ts');
    expect(toolTitle('grep_files', JSON.stringify({ pattern: 'TODO' }))).toBe('搜索内容 · TODO');
  });
  it('参数缺失回落纯标签，未知工具显示原名', () => {
    expect(toolTitle('shell')).toBe('执行命令');
    expect(toolTitle('mcp_tool_x')).toBe('mcp_tool_x');
    expect(toolTitle('')).toBe('工具调用');
  });
  it('truncateMid 中段截断保留首尾', () => {
    expect(truncateMid('abcdef', 5)).toBe('ab…ef');
    expect(truncateMid('abc', 5)).toBe('abc');
  });
});

describe('runningLabel 运行中动词', () => {
  it('按桶派生动词（渐变流动文字承载运行态）', () => {
    expect(runningLabel('shell')).toBe('正在执行命令');
    expect(runningLabel('read_file')).toBe('正在读取文件');
    expect(runningLabel('write_file')).toBe('正在写入文件');
    expect(runningLabel('edit_file')).toBe('正在编辑文件');
    expect(runningLabel('grep_files')).toBe('正在查阅');
    expect(runningLabel('mcp_unknown')).toBe('执行中');
  });
});

describe('toolStatsText 组头语义统计句', () => {
  it('进行中「查阅/执行/修改」双形态', () => {
    const items = [
      tool('1', 'read_file', 'ok', { path: 'a' }),
      tool('2', 'shell', 'running', { command: 'ls' }),
      tool('3', 'edit_file', 'ok', { path: 'b.ts' }),
    ];
    expect(toolStatsText(items, false)).toBe('查阅 1 项，执行 1 命令，修改 1 文件');
    expect(toolStatsText(items, true)).toBe('已查阅 1 项，已执行 1 命令，已修改 1 文件');
  });
  it('修改桶按 path 去重，路径未知计入「修改 N 次（路径未知）」', () => {
    const items = [
      tool('1', 'edit_file', 'ok', { path: 'a.ts' }),
      tool('2', 'write_file', 'ok', { path: 'a.ts' }),
      tool('3', 'edit_file', 'ok'),
    ];
    expect(toolStatsText(items, true)).toBe('已修改 1 文件，修改 1 次（路径未知）');
  });
  it('全不可分类回落空串（调用方回落「N 个工具调用」），混合组补「其他 N 项」', () => {
    expect(toolStatsText([tool('1', 'mcp_x'), tool('2', 'mcp_y')], true)).toBe('');
    const mixed = [tool('1', 'read_file', 'ok', { path: 'a' }), tool('2', 'mcp_x')];
    expect(toolStatsText(mixed, true)).toBe('已查阅 1 项，其他 1 项');
  });
});

describe('activeGroupItem / allSettled / failedCount', () => {
  it('活动行取倒序最后一个 running；全落定判定；失败计数', () => {
    const items = [
      tool('1', 'shell', 'running', {}),
      tool('2', 'shell', 'running', {}),
      tool('3', 'read_file', 'ok', { path: 'a' }),
    ];
    expect(activeGroupItem(items)?.id).toBe('2');
    expect(allSettled(items)).toBe(false);
    expect(allSettled([tool('1', 'shell', 'ok'), tool('2', 'shell', 'unknown')])).toBe(true);
    expect(failedCount([tool('1', 'shell', 'failed'), tool('2', 'shell', 'ok')])).toBe(1);
  });
  it('无 running 返回 null', () => {
    expect(activeGroupItem([tool('1', 'shell', 'ok')])).toBeNull();
  });
});

describe('changeGroupFiles 修改组文件清单', () => {
  it('全修改组返回去重路径，混桶/缺路径返回 null', () => {
    expect(changeGroupFiles([tool('1', 'edit_file', 'ok', { path: 'a.ts' })])).toEqual(['a.ts']);
    expect(
      changeGroupFiles([
        tool('1', 'edit_file', 'ok', { path: 'a.ts' }),
        tool('2', 'edit_file', 'ok', { path: 'b.ts' }),
        tool('3', 'edit_file', 'ok', { path: 'a.ts' }),
      ]),
    ).toEqual(['a.ts', 'b.ts']);
    expect(
      changeGroupFiles([tool('1', 'edit_file', 'ok', { path: 'a.ts' }), tool('2', 'shell')]),
    ).toBeNull();
    expect(changeGroupFiles([tool('1', 'edit_file', 'ok')])).toBeNull();
    expect(changeGroupFiles([])).toBeNull();
  });
});
