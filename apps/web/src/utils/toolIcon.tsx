// 每工具小图标（按工具名语义映射，手写内联 SVG 极简集——
// 不引入图标库依赖：12-14px 单色线性描边，currentColor 跟随文字色）。
// 主行左侧承载工具身份（16px）；组内隐藏（组头图标已承载——参照实现组内
// 隐藏 data-summary-leading-icon）。

/** 图标名集合：terminal=执行命令 / eye=读取 / search=查找搜索 / pen=写入编辑 /
 *  image=截图 / bubble=提问 / plug=MCP 外接工具 / session=子代理通信（启动 /
 *  发消息 / 查状态）/ wrench=兜底。 */
export type ToolIconName =
  'terminal' | 'eye' | 'search' | 'pen' | 'image' | 'bubble' | 'plug' | 'session' | 'wrench';

/**
 * MCP 工具来源解析（审计 P3 #20）：MCP 工具名带 slug 命名空间前缀
 * （crates/mcp NamedToolset 形态 `mcp__{slug}__{tool}`，naming_test 同源）——
 * 前缀本身携带 server 来源信息，无需后端 wire 扩展即可渲染来源徽标。
 * 命中返回 slug（`mcp__fs__read_file` → `fs`），非 MCP 工具返回 null。
 */
export function mcpSourceOf(tool: string): string | null {
  const m = /^mcp__([A-Za-z0-9_-]+)__/.exec((tool ?? '').trim());
  return m?.[1] ?? null;
}

/** 工具名 → 图标名（与 toolTitle 同款归一口径：派生标签按首个「 · 」分段取原名；
 *  deriveToolLabel 的中文派生段「搜索 / 文件操作」一并覆盖）。 */
export function toolIconName(tool: string): ToolIconName {
  const base = (tool ?? '').trim().split(' · ')[0] ?? '';
  // MCP 外接工具族专用图标（plug）——区分于内置工具与未知兜底 wrench；
  // 前缀判定优先于名称语义（mcp__fs__read_file 是外接工具非内置 read_file）
  if (mcpSourceOf(base) !== null) return 'plug';
  if (base === 'shell' || base === '执行命令') return 'terminal';
  // 读取行用放大镜（参照实现 file-read 行图标即 lucide search）
  if (base === 'read_file' || base === '读取文件') return 'search';
  if (base === 'glob_files' || base === '查找文件') return 'search';
  if (base === 'grep_files' || base === '搜索内容' || base === '搜索') return 'search';
  if (base === 'write_file' || base === '写入文件') return 'pen';
  if (base === 'edit_file' || base === '编辑文件') return 'pen';
  if (base === 'screenshot') return 'image';
  if (base === 'ask_user') return 'bubble';
  // 子代理通信族（发消息 / 查状态——启动行不入组不出图标，图标族归属一并覆盖）
  if (base === 'message_subagent' || base === 'subagent_status' || base === 'start_subagent')
    return 'session';
  return 'wrench';
}

// 24 viewBox 线性路径（lucide 风格手绘简化：fill=none + stroke currentColor）
const PATHS: Record<ToolIconName, React.ReactNode> = {
  terminal: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="m7 9 3 3-3 3" />
      <path d="M13 15h4" />
    </>
  ),
  eye: (
    <>
      <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z" />
      <circle cx="12" cy="12" r="3" />
    </>
  ),
  search: (
    <>
      <circle cx="11" cy="11" r="7" />
      <path d="m21 21-4.3-4.3" />
    </>
  ),
  pen: (
    <>
      <path d="M12 20h9" />
      <path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z" />
    </>
  ),
  image: (
    <>
      <rect x="3" y="3" width="18" height="18" rx="2" />
      <circle cx="9" cy="9" r="2" />
      <path d="m21 15-4.5-4.5L5 21" />
    </>
  ),
  bubble: <path d="M4 5h16v11H9l-5 4V5z" />,
  // 子代理通信（父节点 → 子节点的链路）
  session: (
    <>
      <circle cx="6" cy="6" r="2.5" />
      <circle cx="18" cy="18" r="2.5" />
      <path d="M6 8.5v3a4 4 0 0 0 4 4h3" />
    </>
  ),
  // MCP 外接工具（lucide plug 风格手绘：插头 + 引脚）
  plug: (
    <>
      <path d="M12 22v-5" />
      <path d="M9 8V2" />
      <path d="M15 8V2" />
      <path d="M18 8v5a6 6 0 0 1-12 0V8Z" />
    </>
  ),
  wrench: (
    <path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" />
  ),
};

/** 工具小图标（12-14px 单色线性 SVG；aria-hidden 纯装饰，data-icon 供测试断言）。 */
export function ToolIcon(props: { tool: string; size?: number; className?: string }) {
  const name = toolIconName(props.tool);
  const size = props.size ?? 13;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={props.className}
      aria-hidden
      data-testid="tool-icon"
      data-icon={name}
    >
      {PATHS[name]}
    </svg>
  );
}
