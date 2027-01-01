// 工具展示/分组语义纯函数测试（语义统计句/分桶/标题派生/活动行/文件清单逐函数覆盖）。
import { describe, expect, it } from 'vitest';
import {
  activeGroupItem,
  allSettled,
  changeGroupFiles,
  classifyTool,
  diffCountsOf,
  diffRowsOf,
  failedCount,
  fileNameOf,
  fileContentOf,
  filePathOf,
  isErrorResponse,
  isGroupableTool,
  isNoiseTool,
  needsCommandClamp,
  parseUnifiedDiff,
  remainingArgsJson,
  runningLabel,
  shellCommand,
  toolBodyKind,
  toolImageOf,
  toolKindLabel,
  toolStatsText,
  toolSummaryText,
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
  it('对齐参照 A0：会话族（父子通信）入组；未识别 / MCP 无归类族不入组；审批等待不入组', () => {
    expect(isGroupableTool(tool('5', 'subagent_status'))).toBe(true);
    expect(isGroupableTool(tool('6', 'message_subagent'))).toBe(true);
    expect(isGroupableTool(tool('7', 'mcp__fs__read_file'))).toBe(false);
    expect(isGroupableTool(tool('8', 'some_future_tool'))).toBe(false);
    expect(isGroupableTool({ ...tool('9', 'shell'), status: 'held' })).toBe(false);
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
  it('长命令标题不中段截断（全文交 CSS 单行省略——中段省略号会切烂 URL/路径）', () => {
    const long =
      'Get-Date -Format s; node -e "fetch(https://api.example.com/newest?q=AI&limit=10)"';
    expect(toolTitle('shell', JSON.stringify({ command: long }))).toBe(`执行命令 · ${long}`);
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
    // 完成态的路径未知也带「已」（参照 Khn 的 unresolved.completed 文案）
    expect(toolStatsText(items, true)).toBe('已修改 1 文件，已修改 1 次（路径未知）');
    expect(toolStatsText(items, false)).toBe('修改 1 文件，修改 1 次（路径未知）');
  });
  it('会话族（父子通信）计入执行桶（参照 Khn：run 与 session 同计）', () => {
    const items = [
      tool('1', 'subagent_status', 'ok', { id: 'sa-1' }),
      tool('2', 'shell', 'ok', { command: 'ls' }),
      tool('3', 'message_subagent', 'ok', { id: 'sa-1' }),
    ];
    expect(toolStatsText(items, true)).toBe('已执行 3 命令');
  });
  it('全不可分类（未识别 / MCP）回落空串——此类行不入摘要组，由 groupStatsText 回落「思考」', () => {
    expect(toolStatsText([tool('1', 'mcp_x'), tool('2', 'mcp_y')], true)).toBe('');
    // 混合序列里的未识别工具不入组（isGroupableTool=false），统计句只计可归类成员
    const mixed = [tool('1', 'read_file', 'ok', { path: 'a' })];
    expect(toolStatsText(mixed, true)).toBe('已查阅 1 项');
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

// ── 卡体展开派生（ToolCard 展开体消费）──

describe('toolBodyKind 展开体形态分类', () => {
  it('shell 走命令块，写/读文件走文件块，其余走参数段', () => {
    expect(toolBodyKind('shell')).toBe('shell');
    expect(toolBodyKind('write_file')).toBe('file');
    expect(toolBodyKind('edit_file')).toBe('file');
    expect(toolBodyKind('read_file')).toBe('file');
    expect(toolBodyKind('glob_files')).toBe('params');
    expect(toolBodyKind('grep_files')).toBe('params');
    expect(toolBodyKind('ask_user')).toBe('params');
    expect(toolBodyKind('mcp_unknown_tool')).toBe('params');
  });
  it('回放派生标签（「shell · cmd」形态）按首段归一', () => {
    expect(toolBodyKind('shell · cargo build')).toBe('shell');
    expect(toolBodyKind('读取文件 · a.rs')).toBe('file');
    expect(toolBodyKind('搜索 · TODO')).toBe('params');
  });
});

describe('shellCommand / filePathOf / fileContentOf 参数派生', () => {
  it('shell 取 command/cmd；文件取 path；write 内容取 content', () => {
    expect(shellCommand(JSON.stringify({ command: 'cargo build' }))).toBe('cargo build');
    expect(shellCommand(JSON.stringify({ cmd: 'ls' }))).toBe('ls');
    expect(shellCommand(JSON.stringify({ other: 1 }))).toBe('');
    expect(shellCommand(undefined)).toBe('');
    expect(filePathOf(JSON.stringify({ path: 'src/main.rs' }))).toBe('src/main.rs');
    expect(filePathOf(JSON.stringify({ file_path: 'a.txt' }))).toBe('a.txt');
    expect(fileContentOf(JSON.stringify({ path: 'a.txt', content: 'hello\nworld' }))).toBe(
      'hello\nworld',
    );
    // read_file 无 content 键（读取正文在结果侧不在参数侧）
    expect(fileContentOf(JSON.stringify({ path: 'a.rs' }))).toBe('');
  });
  it('非法 JSON 参数安全回落空串', () => {
    expect(shellCommand('{broken')).toBe('');
    expect(filePathOf('"plain-string"')).toBe('');
  });
});

describe('remainingArgsJson 剔除专段键后的参数段', () => {
  it('剔除已展示键，剩余键 JSON null,2 格式化', () => {
    const args = JSON.stringify({ path: 'a.txt', content: 'x', encoding: 'utf8' });
    expect(remainingArgsJson(args, ['path', 'content'])).toBe('{\n  "encoding": "utf8"\n}');
  });
  it('无剩余键返回空串（参数段不渲染）；无 args 返回空串', () => {
    expect(remainingArgsJson(JSON.stringify({ path: 'a.txt' }), ['path'])).toBe('');
    expect(remainingArgsJson(undefined)).toBe('');
    expect(remainingArgsJson('{}')).toBe('');
  });
  it('edit_file 的 old/new 留在参数段', () => {
    const args = JSON.stringify({ path: 'a.rs', old: 'foo', new: 'bar' });
    expect(remainingArgsJson(args, ['path'])).toContain('"old": "foo"');
    expect(remainingArgsJson(args, ['path'])).toContain('"new": "bar"');
  });
});

describe('needsCommandClamp 命令钳制判定', () => {
  it('超 2 行或单行超长需要「展开全部」，短命令不需要', () => {
    expect(needsCommandClamp('ls')).toBe(false);
    expect(needsCommandClamp('echo a\necho b')).toBe(false);
    expect(needsCommandClamp('echo a\necho b\necho c')).toBe(true);
    expect(needsCommandClamp('x'.repeat(161))).toBe(true);
    expect(needsCommandClamp('x'.repeat(160))).toBe(false);
    expect(needsCommandClamp('')).toBe(false);
  });
});

describe('parseUnifiedDiff metaZone 分类', () => {
  it('hunk 体内 --- / +++ 开头行按增删内容归红绿，不再误判 meta', () => {
    // 文件内容本身含 ---/+++ 很常见（如删除 SQL 注释 `-- note` 生成 diff 行 `--- note`）
    const rows = parseUnifiedDiff(
      [
        '--- a/config.sql',
        '+++ b/config.sql',
        '@@ -1,3 +1,3 @@',
        ' ctx line',
        '--- 删除的内容行',
        '+++ 新增的内容行',
        ' unchanged',
      ].join('\n'),
    );
    expect(rows).toEqual([
      { type: 'meta', text: '--- a/config.sql' },
      { type: 'meta', text: '+++ b/config.sql' },
      { type: 'hunk', text: '@@ -1,3 +1,3 @@' },
      { type: 'ctx', text: 'ctx line' },
      { type: 'del', text: '-- 删除的内容行' },
      { type: 'add', text: '++ 新增的内容行' },
      { type: 'ctx', text: 'unchanged' },
    ]);
  });
  it('真 meta 头（--- a/file / +++ b/file）在首个 @@ 之前仍判 meta；第二个 hunk 体内同样生效', () => {
    const rows = parseUnifiedDiff(
      [
        '--- a/file.txt',
        '+++ b/file.txt',
        '@@ -1 +1 @@',
        '-old',
        '+new',
        '@@ -5 +5 @@',
        '--- hunk2 体内内容',
        '+++ hunk2 体内内容',
      ].join('\n'),
    );
    expect(rows).toEqual([
      { type: 'meta', text: '--- a/file.txt' },
      { type: 'meta', text: '+++ b/file.txt' },
      { type: 'hunk', text: '@@ -1 +1 @@' },
      { type: 'del', text: 'old' },
      { type: 'add', text: 'new' },
      { type: 'hunk', text: '@@ -5 +5 @@' },
      { type: 'del', text: '-- hunk2 体内内容' },
      { type: 'add', text: '++ hunk2 体内内容' },
    ]);
  });
  it('无 @@ 的退化输入维持全 meta 口径，无增删行返回 null', () => {
    expect(parseUnifiedDiff('--- a/f\n+++ b/f')).toBeNull();
  });
});

describe('isErrorResponse 失败形态判定', () => {
  it('带非 null "error" 键即失败（translate 失败口径同款）；无 error 键非失败', () => {
    expect(isErrorResponse({ error: 'permission denied' })).toBe(true);
    expect(isErrorResponse({ error: null })).toBe(false);
    expect(isErrorResponse({ bytes: 128, diff: '@@ -0,0 +1 @@' })).toBe(false);
    expect(isErrorResponse(undefined)).toBe(false);
  });
});

describe('diffRowsOf args 构造兜底开关', () => {
  const args = JSON.stringify({ path: 'x.rs', content: 'hello' });
  it('默认放行兜底（成功态既有行为不变）：write_file content → 全 add', () => {
    expect(diffRowsOf(undefined, args)?.every((r) => r.type === 'add')).toBe(true);
  });
  it('兜底关闭（失败态口径）：无 response.diff 时返回 null；原生 diff 字段路径不受影响', () => {
    expect(diffRowsOf(undefined, args, false)).toBeNull();
    const diff = '--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b';
    expect(diffRowsOf({ diff }, args, false)?.map((r) => r.type)).toEqual([
      'meta',
      'meta',
      'hunk',
      'del',
      'add',
    ]);
  });
});

describe('toolKindLabel 工具动作标签（参照 kindLabel：五族两态动词）', () => {
  it('shell 执行 / read 读取 / search 搜索 / write 写入 / edit 编辑', () => {
    expect([toolKindLabel('shell', true), toolKindLabel('shell', false)]).toEqual([
      '正在执行',
      '已执行',
    ]);
    expect([toolKindLabel('read_file', true), toolKindLabel('read_file', false)]).toEqual([
      '正在读取',
      '已读取',
    ]);
    expect([toolKindLabel('grep_files', true), toolKindLabel('glob_files', false)]).toEqual([
      '正在搜索',
      '已搜索',
    ]);
    expect([toolKindLabel('write_file', true), toolKindLabel('write_file', false)]).toEqual([
      '正在写入',
      '已写入',
    ]);
    expect([toolKindLabel('edit_file', true), toolKindLabel('edit_file', false)]).toEqual([
      '正在编辑',
      '已编辑',
    ]);
  });
  it('回放派生标签取分类段；MCP 恒 MCP；未识别回落原名；空名回落「工具调用」', () => {
    expect(toolKindLabel('执行命令 · ls', false)).toBe('已执行');
    expect(toolKindLabel('读取文件', true)).toBe('正在读取');
    // 「文件操作」是回放派生标签（工具名缺席时按 path 兜底）——读写改不分，
    // 动作名原样出（不猜「已编辑」）
    expect(toolKindLabel('文件操作 · a.rs', false)).toBe('文件操作');
    expect(toolKindLabel('文件操作 · a.rs', true)).toBe('文件操作');
    expect(toolKindLabel('mcp__filesystem__read_file', true)).toBe('MCP');
    expect(toolKindLabel('', false)).toBe('工具调用');
  });
  it('子代理通信族（参照 sendMessage / session 族文案）：发消息 / 查状态两态动词', () => {
    expect(toolKindLabel('message_subagent', true)).toBe('正在发送消息');
    expect(toolKindLabel('message_subagent', false)).toBe('消息');
    expect(toolKindLabel('subagent_status', true)).toBe('正在查看状态');
    expect(toolKindLabel('subagent_status', false)).toBe('查看状态');
  });
});

describe('toolSummaryText 工具行摘要主文本（参照 primaryText / secondaryText）', () => {
  it('shell 取命令（command / cmd 键）；读改文件取路径；搜索类取「查找 {pattern}」', () => {
    expect(toolSummaryText('shell', JSON.stringify({ command: 'ls -la' }))).toEqual({
      text: 'ls -la',
      kind: 'command',
    });
    expect(toolSummaryText('shell', JSON.stringify({ cmd: 'pwd' }))).toEqual({
      text: 'pwd',
      kind: 'command',
    });
    expect(toolSummaryText('read_file', JSON.stringify({ path: '/tmp/a.rs' }))).toEqual({
      text: '/tmp/a.rs',
      kind: 'path',
    });
    expect(
      toolSummaryText('edit_file', JSON.stringify({ file_path: 'b.rs', old: 'x', new: 'y' })),
    ).toEqual({
      text: 'b.rs',
      kind: 'path',
    });
    expect(toolSummaryText('grep_files', JSON.stringify({ pattern: 'TODO' }))).toEqual({
      text: '查找 TODO',
      kind: 'query',
    });
    expect(toolSummaryText('glob_files', JSON.stringify({ glob: '**/*.md' }))).toEqual({
      text: '查找 **/*.md',
      kind: 'query',
    });
  });
  it('无主文本：缺参数 / 非本族键 / 未识别工具 → 空串（由动作标签承担）', () => {
    expect(toolSummaryText('shell')).toEqual({ text: '', kind: '' });
    expect(toolSummaryText('shell', 'not json')).toEqual({ text: '', kind: '' });
    expect(toolSummaryText('read_file', JSON.stringify({ pattern: 'x' }))).toEqual({
      text: '',
      kind: '',
    });
    expect(toolSummaryText('message_subagent', JSON.stringify({ task: '去调研' }))).toEqual({
      text: '',
      kind: '',
    });
  });
});

describe('fileNameOf 路径取文件名', () => {
  it('正反斜杠分隔取末段；无分隔符原样', () => {
    expect(fileNameOf('D:\\code\\rust\\a.rs')).toBe('a.rs');
    expect(fileNameOf('/tmp/调研报告.md')).toBe('调研报告.md');
    expect(fileNameOf('README')).toBe('README');
  });
});

describe('diffCountsOf diff 增删计数（diffCount「+N / −N」数据源）', () => {
  it('统计 add / del 行；无增删行或无 diff 返回 null', () => {
    const rows = diffRowsOf({
      diff: '--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-旧一\n-旧二\n ctx\n+新一',
    });
    expect(diffCountsOf(rows)).toEqual({ add: 1, del: 2 });
    expect(
      diffCountsOf([
        { type: 'ctx', text: 'a' },
        { type: 'hunk', text: '@@' },
      ]),
    ).toBeNull();
    expect(diffCountsOf([])).toBeNull();
    expect(diffCountsOf(null)).toBeNull();
  });
});

describe('toolImageOf 带图工具结果派生（item 282 A-1 折叠豁免 / 仅图片类）', () => {
  const B64 = 'A'.repeat(200);

  it('screenshot / browser_screenshot：{mimeType, base64} → data URL（窄 base64 不够长不算图）', () => {
    expect(toolImageOf('screenshot', { mimeType: 'image/png', base64: B64 })).toEqual({
      url: `data:image/png;base64,${B64}`,
      mime: 'image/png',
    });
    expect(toolImageOf('browser_screenshot', { mimeType: 'image/jpeg', base64: B64 })).toMatchObject(
      { mime: 'image/jpeg' },
    );
    // 回放派生标签（首段归一）
    expect(toolImageOf('screenshot · 详情', { mimeType: 'image/png', base64: B64 })).not.toBeNull();
    // 缺 base64 / 过短 / 非图 mime / 无 response → null
    expect(toolImageOf('screenshot', { mimeType: 'image/png', base64: 'short' })).toBeNull();
    expect(toolImageOf('screenshot', { mimeType: 'text/plain', base64: B64 })).toBeNull();
    expect(toolImageOf('screenshot', undefined)).toBeNull();
  });

  it('mime 大小写归一（item 318 D3）：大写 IMAGE/* 的 screenshot / vision 同判为带图', () => {
    // screenshot：mimeType 大写（此前 startsWith 未小写归一会误判 null）
    expect(toolImageOf('screenshot', { mimeType: 'IMAGE/PNG', base64: B64 })).toEqual({
      url: `data:IMAGE/PNG;base64,${B64}`,
      mime: 'IMAGE/PNG',
    });
    expect(toolImageOf('browser_screenshot', { mimeType: 'Image/Jpeg', base64: B64 })).toMatchObject(
      { mime: 'Image/Jpeg' },
    );
    // vision 产物句柄：mime 大写同样判为图片（保留原始 mime 串）
    expect(
      toolImageOf('vision_crop', { fileId: 'f-1', filename: 'crop.png', mime: 'IMAGE/PNG' }),
    ).toEqual({ fileId: 'f-1', mime: 'IMAGE/PNG', filename: 'crop.png' });
    // 非图大写仍不算图
    expect(toolImageOf('vision_crop', { fileId: 'f-1', mime: 'APPLICATION/PDF' })).toBeNull();
  });

  it('vision_crop/redact/annotate：{fileId, filename, mime} → fileId 句柄；非图/缺 fileId → null', () => {
    for (const name of ['vision_crop', 'vision_redact', 'vision_annotate']) {
      expect(
        toolImageOf(name, { fileId: 'f-1', filename: 'vision-crop-1.png', mime: 'image/png' }),
      ).toEqual({ fileId: 'f-1', mime: 'image/png', filename: 'vision-crop-1.png' });
    }
    expect(toolImageOf('vision_crop', { filename: 'x.png', mime: 'image/png' })).toBeNull();
    expect(toolImageOf('vision_crop', { fileId: 'f-1', mime: 'application/pdf' })).toBeNull();
    expect(toolImageOf('vision_describe', { fileId: 'f-1', mime: 'image/png' })).toBeNull();
  });

  it('非带图工具 / 空名 / 畸形 response → null', () => {
    expect(toolImageOf('shell', { base64: B64, mimeType: 'image/png' })).toBeNull();
    expect(toolImageOf('', { fileId: 'f-1', mime: 'image/png' })).toBeNull();
    expect(toolImageOf('screenshot', 'not-json')).toBeNull();
  });
});
