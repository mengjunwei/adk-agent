// 工具卡/折叠组展示语义纯函数（分桶统计句、语义标题、分组与噪声过滤面）：
// 分桶统计句、语义标题、活动行判定、失败计数、可分组判定、噪声过滤面。
// 全部为纯函数——MessageList 分组派生与 ToolCallGroup/ToolCard 渲染共用，vitest 逐函数覆盖。

/** 解析工具参数（JSON 字符串或已是对象）为对象；解析失败/非对象返回 null。
 * 收 unknown：response 结构化派生（shellExitCode/diffRowsOf/screenshotImageOf）
 * 的入参是 meta.response 原值 unknown。 */
export function parseToolArgs(args?: unknown): Record<string, unknown> | null {
  if (args === null || args === undefined || args === '') return null;
  let v: unknown = args;
  if (typeof v === 'string') {
    try {
      v = JSON.parse(v);
    } catch {
      return null;
    }
  }
  if (v && typeof v === 'object' && !Array.isArray(v)) return v as Record<string, unknown>;
  return null;
}

/** 长文本中段截断（完整值走 title 悬浮提示）：中段省略号保留首尾辨识度。 */
export function truncateMid(s: string, max: number): string {
  if (s.length <= max) return s;
  const half = Math.floor((max - 1) / 2);
  return `${s.slice(0, half)}…${s.slice(-half)}`;
}

function argText(args: Record<string, unknown> | null, keys: string[]): string {
  for (const k of keys) {
    const v = args?.[k];
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return '';
}

/** 工具分桶（对照参照实现 A0 的 explore/run/change/session 四类 + other）。 */
export type ToolBucket = 'explore' | 'run' | 'change' | 'session' | 'other';

// 我方 builtin 工具清单（crates/builtin-tools 注册名，只读对照勿改 crates）：
//   read_file / write_file / edit_file / glob_files / grep_files / shell /
//   screenshot / ask_user / get_context_remaining / env_probe
//   子代理通信族：message_subagent / subagent_status（会话族——父子交互）
const EXPLORE_NAMES = new Set(['read_file', 'glob_files', 'grep_files']);
const RUN_NAMES = new Set(['shell']);
const CHANGE_NAMES = new Set(['write_file', 'edit_file']);
const SESSION_NAMES = new Set(['message_subagent', 'subagent_status']);

/** 工具分桶：查阅（读/搜索/查找）| 执行（shell）| 修改（写/编辑）| 会话（父子
 *  通信）| 其他（提问 / 截图 / 未识别与 MCP 工具——不入摘要组）。 */
export function classifyTool(tool: string): ToolBucket {
  const t = (tool ?? '').trim();
  // 显示标签可能是回放派生标签（"shell · cmd" 形态）——按首个分隔段归一
  const base = t.split(' · ')[0] ?? t;
  if (EXPLORE_NAMES.has(base) || base === '读取文件' || base === '查找文件' || base === '搜索内容') {
    return 'explore';
  }
  if (RUN_NAMES.has(base) || base === '执行命令') return 'run';
  if (CHANGE_NAMES.has(base) || base === '写入文件' || base === '编辑文件') return 'change';
  if (SESSION_NAMES.has(base)) return 'session';
  return 'other';
}

// ── 噪声过滤面（MessageList 渲染层统一过滤；对用户无信息量的内部工具）──
// 清单（对照 crates/builtin-tools 注册面裁定，不随 MCP 工具扩散）：
//   env_probe：环境自探（os/arch/cwd/rustc/pid）——模型启动自检，纯内部信号；
//   get_context_remaining：模型自查剩余 token 预算——用量展示由 UsageBar 承担，
//     聊天流渲染工具卡对用户零信息量（零信息量裁定同样适用于该工具）。
const NOISE_TOOLS = new Set(['env_probe', 'get_context_remaining']);

/** 是否噪声工具（渲染层直接不渲染该工具卡）。 */
export function isNoiseTool(tool: string): boolean {
  return NOISE_TOOLS.has((tool ?? '').trim());
}

/** 组内单条工具项的最小形态（ToolCallItem 结构子集；held = 确认挂起等待态，
 * aborted = 真实中断终态——用户打断收尾，中性"已中止"非审批等待）。 */
export interface GroupableToolRef {
  kind: 'tool';
  tool: string;
  status: 'running' | 'ok' | 'failed' | 'unknown' | 'held' | 'aborted';
  args?: string;
  summary?: string;
  response?: unknown;
}

/**
 * 是否可进摘要组（对齐参照实现 A0 的可归类判定）：查阅 / 执行 / 修改 / 会话
 * 四类可归类工具相邻连成一组。独立展示（不入组）的行：
 * - ask_user：提问卡必须可见（等待用户回答）
 * - screenshot：截屏特化卡（结果即图片，折叠无意义）
 * - 审批等待（held）：等用户决定，必须可见
 * - 未识别工具 / MCP：无归类族，参照实现不折进摘要组（逐行独立呈现）
 */
export function isGroupableTool(item: UiToolLike): boolean {
  if (!item || item.kind !== 'tool') return false;
  if (item.status === 'held') return false;
  return classifyTool(item.tool) !== 'other';
}

/** MessageList 消费侧的工具项别名（避免循环依赖 state/chat）。 */
export interface UiToolLike {
  kind: 'tool';
  id: string;
  tool: string;
  status: GroupableToolRef['status'];
  args?: string;
  summary?: string;
  response?: unknown;
}

/**
 * 工具语义标题（卡片主行 / 组头活动行共用）：
 * shell 显示命令文本、文件类显示路径、搜索类显示 pattern，其余显示工具名。
 */
export function toolTitle(tool: string, args?: string | null): string {
  const t = (tool ?? '').trim();
  const a = parseToolArgs(args);
  if (t === 'write_todos' || t === 'update_todo') return '任务清单';
  switch (classifyTool(t)) {
    case 'run': {
      const cmd = argText(a, ['command', 'cmd']);
      return cmd ? `执行命令 · ${cmd}` : '执行命令';
    }
    case 'change': {
      const p = argText(a, ['path', 'file_path', 'file']);
      const label = t === 'write_file' || t === '写入文件' ? '写入文件' : '编辑文件';
      return p ? `${label} · ${p}` : label;
    }
    case 'explore': {
      const p = argText(a, ['path', 'file_path', 'pattern', 'glob', 'query']);
      if (t === 'read_file' || t === '读取文件') {
        return p ? `读取文件 · ${p}` : '读取文件';
      }
      if (t === 'glob_files' || t === '查找文件') {
        return p ? `查找文件 · ${p}` : '查找文件';
      }
      if (t === 'grep_files' || t === '搜索内容') {
        return p ? `搜索内容 · ${p}` : '搜索内容';
      }
      break;
    }
    case 'other':
      break;
    case 'session':
      break;
  }
  return t || '工具调用';
}

/** 运行中动词标签（渐变流动文字承载运行态，无 spinner pill）。 */
export function runningLabel(tool: string): string {
  const base0 = (tool ?? '').trim().split(' · ')[0] ?? '';
  if (base0 === 'write_todos' || base0 === 'update_todo') return '正在更新任务清单';
  switch (classifyTool(tool)) {
    case 'run':
      return '正在执行命令';
    case 'change':
      return classifyTool(tool) === 'change' && (tool ?? '').trim().startsWith('write_file')
        ? '正在写入文件'
        : '正在编辑文件';
    case 'explore':
      return (tool ?? '').trim().startsWith('read_file') ? '正在读取文件' : '正在查阅';
    case 'session':
      return toolKindLabel(tool, true);
    case 'other':
      return '执行中';
  }
}

/** 工具原名（派生标签「分类 · 细节」形态取首段；MCP 全名保留）。 */
function baseToolName(tool: string): string {
  return (tool ?? '').trim().split(' · ')[0] ?? '';
}

/**
 * 工具动作标签（对齐参照实现 kindLabel）：按工具族给出运行中 / 完成两态动词——
 * shell「正在执行 / 已执行」、读取「正在读取 / 已读取」、搜索「正在搜索 / 已搜索」、
 * 写入「正在写入 / 已写入」、编辑「正在编辑 / 已编辑」、子代理发消息「正在发送
 * 消息 / 消息」、查子代理状态「正在查看状态 / 查看状态」（参照 sendMessage /
 * session 族文案）。MCP 工具恒「MCP」；回放派生标签（「文件操作 · a.rs」）取
 * 分类段；未识别工具回落原名。
 */
export function toolKindLabel(tool: string, running: boolean): string {
  const base = baseToolName(tool);
  if (base === 'write_todos' || base === 'update_todo') {
    return running ? '正在更新任务清单' : '任务清单';
  }
  const bucket = classifyTool(tool);
  if (bucket === 'run') return running ? '正在执行' : '已执行';
  if (base === 'read_file' || base === '读取文件') return running ? '正在读取' : '已读取';
  if (bucket === 'explore') return running ? '正在搜索' : '已搜索';
  if (base === 'write_file' || base === '写入文件') return running ? '正在写入' : '已写入';
  if (bucket === 'change') return running ? '正在编辑' : '已编辑';
  if (base === 'message_subagent') return running ? '正在发送消息' : '消息';
  if (base === 'subagent_status') return running ? '正在查看状态' : '查看状态';
  if (base === 'screenshot') return running ? '正在截图' : '已截图';
  if (base === 'ask_user' || base === '提问') return '提问';
  if (/^mcp__/.test(base)) return 'MCP';
  return base || '工具调用';
}

/** 摘要主文本形态（对齐参照实现 primaryText / secondaryText）。 */
export interface ToolSummary {
  /** 展示文本（命令 / 文件路径 / 「查找 {pattern}」；空串 = 无主文本） */
  text: string;
  kind: 'command' | 'path' | 'query' | '';
}

/**
 * 工具行摘要主文本（对齐参照实现：shell 取命令、文件读写取路径、搜索类取
 * 「查找 {pattern}」；其余工具无主文本——由动作标签承担）。只做文本派生，
 * 文件名截取见 fileNameOf。
 */
export function toolSummaryText(tool: string, args?: string | null): ToolSummary {
  const base = baseToolName(tool);
  const bucket = classifyTool(tool);
  if (bucket === 'run') {
    const cmd = shellCommand(args);
    return cmd ? { text: cmd, kind: 'command' } : { text: '', kind: '' };
  }
  if (base === 'read_file' || base === '读取文件' || bucket === 'change') {
    const p = filePathOf(args);
    return p ? { text: p, kind: 'path' } : { text: '', kind: '' };
  }
  if (bucket === 'explore') {
    const q = argText(parseToolArgs(args), ['pattern', 'query', 'glob']);
    return q ? { text: `查找 ${q}`, kind: 'query' } : { text: '', kind: '' };
  }
  return { text: '', kind: '' };
}

/** 路径 → 文件名（两侧斜杠分隔取末段；无分隔符原样返回）。 */
export function fileNameOf(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

/** diff 行增删计数（diffCount「+N / −N」的数据源；无增删行返回 null）。 */
export function diffCountsOf(rows: DiffRow[] | null): { add: number; del: number } | null {
  if (!rows) return null;
  let add = 0;
  let del = 0;
  for (const r of rows) {
    if (r.type === 'add') add += 1;
    else if (r.type === 'del') del += 1;
  }
  return add || del ? { add, del } : null;
}

/**
 * 组头语义统计句（对齐参照实现 Khn）：
 *   进行中「查阅 N 项，执行 N 命令，修改 N 文件」；完成「已查阅 / 已执行 / 已修改」。
 * 执行桶含会话族（父子通信计入命令数）；修改桶按 path 去重，路径未知计入
 * 「修改 N 次（路径未知）」（完成态「已修改 N 次（路径未知）」）。
 * 组内只有思考行 / 全不可分类 → 空串（调用方回落「思考」）。
 */
export function toolStatsText(items: GroupableToolRef[], completed: boolean): string {
  let explore = 0;
  let run = 0;
  let unresolved = 0;
  const files = new Set<string>();
  for (const it of items) {
    const bucket = classifyTool(it.tool);
    if (bucket === 'explore') {
      explore += 1;
    } else if (bucket === 'run' || bucket === 'session') {
      run += 1;
    } else if (bucket === 'change') {
      const a = parseToolArgs(it.args);
      const p = argText(a, ['path', 'file_path', 'file']);
      if (p) files.add(p);
      else unresolved += 1;
    }
  }
  const parts: string[] = [];
  if (explore) parts.push(`${completed ? '已查阅' : '查阅'} ${explore} 项`);
  if (run) parts.push(`${completed ? '已执行' : '执行'} ${run} 命令`);
  if (files.size) parts.push(`${completed ? '已修改' : '修改'} ${files.size} 文件`);
  if (unresolved) parts.push(`${completed ? '已修改' : '修改'} ${unresolved} 次（路径未知）`);
  return parts.join('，');
}

/** 组内当前活动项（参照 Jhn：倒序找最后一个在途项——流式思考行 / running 工具）。 */
export function activeGroupItem<T extends { status: GroupableToolRef['status'] }>(
  items: T[],
): T | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it && it.status === 'running') return it;
  }
  return null;
}

/** 组内失败数（失败必须在组头 pill 可见——折叠也不许吞掉失败）。 */
export function failedCount(items: GroupableToolRef[]): number {
  return items.filter((it) => it.status === 'failed').length;
}

/** 组内是否全部落定（无 running）。 */
export function allSettled(items: GroupableToolRef[]): boolean {
  return items.every((it) => it.status !== 'running');
}

/**
 * 修改组文件清单：整组全是修改类且路径均可知时
 * 返回去重路径数组，否则 null（组头收起态回落统计句）。
 */
export function changeGroupFiles(items: GroupableToolRef[]): string[] | null {
  if (!items.length) return null;
  const files: string[] = [];
  const seen = new Set<string>();
  for (const it of items) {
    if (classifyTool(it.tool) !== 'change') return null;
    const a = parseToolArgs(it.args);
    const p = argText(a, ['path', 'file_path', 'file']);
    if (!p) return null;
    if (!seen.has(p)) {
      seen.add(p);
      files.push(p);
    }
  }
  return files;
}

// ── 卡体展开派生（ToolCard 展开体消费；键名对照 crates/builtin-tools 只读口径）──
//   shell=command；read_file=path(+start_line/end_line)；write_file=path+content；
//   edit_file=path+old+new；glob/grep=pattern

/** 展开体形态：shell（命令块+输出）| file（路径+内容）| params（参数 JSON 段）。 */
export type ToolBodyKind = 'shell' | 'file' | 'params' | 'todos';

/**
 * 展开体形态分类：shell 工具走命令块；写/读文件走文件块（路径+content 内容）；
 * 其余（glob/grep/ask_user/MCP 未识别）走参数段。
 */
export function toolBodyKind(tool: string): ToolBodyKind {
  if (classifyTool(tool) === 'run') return 'shell';
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  if (classifyTool(tool) === 'change') return 'file';
  if (base === 'read_file' || base === '读取文件') return 'file';
  if (base === 'write_todos' || base === 'update_todo') return 'todos';
  return 'params';
}

/** shell 命令派生（command/cmd 首个非空字符串键）。 */
export function shellCommand(args?: string | null): string {
  return argText(parseToolArgs(args), ['command', 'cmd']);
}

/** 文件路径派生（path/file_path/file）。 */
export function filePathOf(args?: string | null): string {
  return argText(parseToolArgs(args), ['path', 'file_path', 'file']);
}

/** 文件内容派生（content——write_file 写入正文；read_file 无此键）。 */
export function fileContentOf(args?: string | null): string {
  return argText(parseToolArgs(args), ['content']);
}

/**
 * 展开体「参数」段 JSON（剔除已在专段展示的键后 JSON.stringify(obj, null, 2)）；
 * 无剩余键返回空串（参数段不渲染，避免空壳段）。
 */
export function remainingArgsJson(
  args?: string | null,
  shownKeys: readonly string[] = [],
): string {
  const a = parseToolArgs(args);
  if (!a) return '';
  const shown = new Set(shownKeys);
  const rest: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(a)) {
    if (!shown.has(k)) rest[k] = v;
  }
  if (!Object.keys(rest).length) return '';
  try {
    return JSON.stringify(rest, null, 2);
  } catch {
    return '';
  }
}

/**
 * 命令块是否需要「展开全部」钳制钮（默认 line-clamp-2）：>2 行（换行 ≥2）
 * 或单行超长（>160 字符——jsdom 无布局无法量测 scrollHeight，纯字符派生可单测）。
 */
export function needsCommandClamp(cmd: string): boolean {
  if (!cmd) return false;
  return cmd.split('\n').length > 2 || cmd.length > 160;
}

// ── 响应结构化派生（response 数据面：回放 meta.response 原值，键名对照
//    crates/builtin-tools 只读口径：shell={stdout,stderr,exitCode,timedOut}；
//    write_file={diff,bytes}；edit_file={diff}；screenshot={mimeType,width,height,base64}）──

/** shell 退出码派生（response.exitCode number；非 shell/缺失返回 null）。 */
export function shellExitCode(response?: unknown): number | null {
  const o = parseToolArgs(response);
  const code = o?.['exitCode'];
  return typeof code === 'number' && Number.isFinite(code) ? code : null;
}

/** diff 视图行（五类分类：add/del/hunk/meta/ctx）。 */
export interface DiffRow {
  type: 'add' | 'del' | 'hunk' | 'meta' | 'ctx';
  text: string;
}

/**
 * unified diff 文本 → 红绿行数组（解析规则：首个 `@@` hunk 头**之前**的
 * `---`/`+++` 行 → meta、`@@` → hunk、`+` → add、`-` → del、其余 → ctx）。
 * 非 unified diff 形态（无 +/- 行）返回 null。
 */
export function parseUnifiedDiff(text: string): DiffRow[] | null {
  if (!text.trim()) return null;
  const allLines = text.split('\n');
  // meta 头（--- a/x / +++ b/x）只出现在首个 @@ hunk 头之前；hunk 体内以 --- / +++
  // 开头的行是被增删的内容行（文件内容本身含 ---/+++ 很常见，如删除 SQL 注释
  // `-- note` 生成 diff 行 `--- note`），必须按首字符归 del/add，不能按前缀误判
  // meta 丢红绿语义。算法 port 自成熟 diff 渲染实现的 metaZone
  // 分类（首个 @@ 行索引为 meta/内容分界）。无任何 @@ 的退化输入维持全 meta
  // 口径，由 hasChange 兜底返回 null。
  const firstHunkLine = allLines.findIndex((l) => l.startsWith('@@'));
  const metaZone = firstHunkLine === -1 ? allLines.length : firstHunkLine;
  const rows: DiffRow[] = allLines.map((line, i) => {
    if (i < metaZone && (line.startsWith('--- ') || line.startsWith('+++ '))) {
      return { type: 'meta' as const, text: line };
    } else if (line.startsWith('@@')) {
      return { type: 'hunk' as const, text: line };
    } else if (line.startsWith('+')) {
      return { type: 'add' as const, text: line.slice(1) };
    } else if (line.startsWith('-')) {
      return { type: 'del' as const, text: line.slice(1) };
    }
    return { type: 'ctx' as const, text: line.replace(/^ /, '') };
  });
  const hasChange = rows.some((r) => r.type === 'add' || r.type === 'del');
  return hasChange ? rows : null;
}

/**
 * 响应是否失败形态（isError 判定——后端 translate 失败口径同款：带非 null
 * "error" 键即失败；挂起中间态响应（confirmation_pending 同带 error 键）由
 * status 派生层先分流为 held，不会以 failed/ok 形态进入此判定）。
 */
export function isErrorResponse(response?: unknown): boolean {
  const o = parseToolArgs(response);
  const e = o?.['error'];
  return e !== null && e !== undefined;
}

/**
 * 文件写入类 diff 视图派生：response.diff（unified diff——后端 write_file/
 * edit_file 响应原生字段）优先；无 response（流式期
 * 截断 summary 不可解析）回落 args 构造——edit_file old→del/new→add、
 * write_file content→全 add（新文件无 before 的全量形态）。均无返回 null。
 *
 * `allowArgsFallback`（默认 true）：args 构造兜底开关。失败的工具调用 args
 * 照常含写入字段——兜底会给失败的 write_file/edit_file 渲染红绿"伪成功 diff"
 * 并把错误详情输出块挤出展开体，故调用方须只在成功态放行（ToolCard：status
 * ok/unknown 且响应非 error）。
 */
export function diffRowsOf(
  response: unknown,
  args?: string | null,
  allowArgsFallback = true,
): DiffRow[] | null {
  const o = parseToolArgs(response);
  const diffText = o?.['diff'];
  if (typeof diffText === 'string' && diffText.trim()) {
    const rows = parseUnifiedDiff(diffText);
    if (rows) return rows;
  }
  if (!allowArgsFallback) return null;
  const a = parseToolArgs(args);
  if (!a) return null;
  const old = a['old'];
  const neu = a['new'];
  if (typeof old === 'string' && typeof neu === 'string' && (old || neu)) {
    return [
      ...old.split('\n').map((s) => ({ type: 'del' as const, text: s })),
      ...neu.split('\n').map((s) => ({ type: 'add' as const, text: s })),
    ];
  }
  const content = a['content'];
  if (typeof content === 'string' && content) {
    return content.split('\n').map((s) => ({ type: 'add' as const, text: s }));
  }
  return null;
}

/**
 * screenshot 截图 data URL 派生（response {mimeType, base64}——screen.rs 原生
 * 响应的 data: URL 形态）。缺任一键返回 null。
 */
export function screenshotImageOf(response?: unknown): string | null {
  const o = parseToolArgs(response);
  const b64 = o?.['base64'];
  const mime = o?.['mimeType'];
  // mime 大小写归一（与 ArtifactCard / TurnArtifactsBar 同口径，item 318 D3）
  if (
    typeof b64 === 'string' &&
    b64.length > 100 &&
    typeof mime === 'string' &&
    (mime ?? '').toLowerCase().startsWith('image/')
  ) {
    return `data:${mime};base64,${b64}`;
  }
  return null;
}

// ── 带图工具结果派生（item 282 A-1 图片折叠豁免 / A-3 缩略图共用）──

/** 工具结果图片句柄：screenshot 类 = 内联 data URL；vision 编辑类 = attachments
 *  fileId 句柄（/api/files/{id} 通道，A-3 渲染层经它取 blob；P1 仅用于折叠豁免
 *  判定与锚点）。 */
export interface ToolImage {
  /** data URL（screenshot / browser_screenshot 内联图） */
  url?: string;
  /** attachments 行 UUID（vision_crop / vision_redact / vision_annotate 产物） */
  fileId?: string;
  mime: string;
  filename?: string;
}

const SCREENSHOT_TOOLS = new Set(['screenshot', 'browser_screenshot']);
const VISION_IMAGE_TOOLS = new Set(['vision_crop', 'vision_redact', 'vision_annotate']);

/**
 * toolImageOf：工具行是否带图 + 图片句柄（item 282 A-1；D-282-1 仅图片类豁免）。
 * - screenshot / browser_screenshot：response {mimeType, base64} → data URL（复用
 *   screenshotImageOf；browser_screenshot 回放经 C-1 inline_data 注入同形字段）；
 * - vision_crop / vision_redact / vision_annotate：编辑产物响应 {fileId, filename,
 *   mime}（image/* 才算带图）。
 * 工具名按首段归一（回放派生标签「分类 · 细节」取 `` · `` 前段）；非带图返回 null。
 */
export function toolImageOf(tool: string, response?: unknown): ToolImage | null {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  if (SCREENSHOT_TOOLS.has(base)) {
    const url = screenshotImageOf(response);
    if (!url) return null;
    const o = parseToolArgs(response);
    const mime = typeof o?.['mimeType'] === 'string' ? o['mimeType'] : 'image/png';
    return { url, mime };
  }
  if (VISION_IMAGE_TOOLS.has(base)) {
    const o = parseToolArgs(response);
    const fileId = typeof o?.['fileId'] === 'string' ? o['fileId'] : '';
    const mime = typeof o?.['mime'] === 'string' ? o['mime'] : '';
    if (!fileId || !mime.toLowerCase().startsWith('image/')) return null;
    const filename = typeof o?.['filename'] === 'string' ? o['filename'] : undefined;
    return { fileId, mime, ...(filename ? { filename } : {}) };
  }
  return null;
}


/** todo 清单项（ZCode 逆向契约：content/step/title/text/activeForm 字段兜底、
 *  status 归一 pending|in_progress|completed、priority 可选透传）。 */
export interface TodoItemView {
  id: string;
  content: string;
  activeForm?: string;
  status: 'pending' | 'in_progress' | 'completed';
  priority?: string;
}

function todoItemOf(raw: unknown, i: number): TodoItemView | null {
  if (!raw || typeof raw !== 'object') return null;
  const o = raw as Record<string, unknown>;
  const pick = (...keys: string[]): string => {
    for (const k of keys) {
      const v = o[k];
      if (typeof v === 'string' && v.trim()) return v.trim();
    }
    return '';
  };
  // 字段兜底序列与 ZCode mapTodoItem 同序（content → step → title → text → activeForm）
  const content = pick('content', 'step', 'title', 'text', 'activeForm');
  if (!content) return null;
  const s = typeof o.status === 'string' ? o.status.replace(/-/g, '_').toLowerCase() : '';
  const status =
    s === 'in_progress' || s === 'completed' ? s : 'pending';
  const id = pick('id') || 't' + (i + 1);
  const activeForm = pick('activeForm');
  const priority = pick('priority');
  return {
    id,
    content,
    status,
    ...(activeForm ? { activeForm } : {}),
    ...(priority ? { priority } : {}),
  };
}

/** 清单派生：write_todos/update_todo 响应 {items,revision}（回放面）；响应缺席
 *  回落 args.items（write_todos 流式 running 期即显计划）。非清单形态返回 null。 */
export function todoItemsOf(response: unknown, args?: string | null): TodoItemView[] | null {
  const from = (v: unknown): TodoItemView[] | null => {
    const arr = Array.isArray(v)
      ? v
      : v && typeof v === 'object' && Array.isArray((v as { items?: unknown }).items)
        ? ((v as { items: unknown[] }).items)
        : null;
    if (!arr || arr.length === 0) return null;
    const items = arr.map(todoItemOf).filter((x): x is TodoItemView => x !== null);
    return items.length ? items : null;
  };
  return from(response) ?? from(parseToolArgs(args));
}
