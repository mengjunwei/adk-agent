import { toolTitle, runningLabel } from '@/utils/toolDisplay';
import type { ToolCallItem } from '@/state/chat';

/**
 * 工具卡（语义化，对齐 cortex ToolCallCard 精简版）：
 * 主行 = 语义标题（shell 显示命令、文件类显示路径，等宽截断、title 悬浮看全文）；
 * 状态承载：running 渐变动词（无 spinner pill）/ ok 静默 ✓ / failed 红显错误摘要 /
 * unknown 中性灰（回放孤儿：结果未记录，恒已结束）。
 */
export function ToolCard(props: { item: ToolCallItem }) {
  const { item } = props;
  const title = toolTitle(item.tool, item.args);
  return (
    <div
      className="my-1.5 rounded-lg border border-slate-200 bg-slate-50 px-3 py-1.5 text-sm"
      data-testid="tool-card"
      data-status={item.status}
    >
      <div className="flex items-center gap-2">
        {item.status === 'ok' ? (
          <span className="text-xs font-bold leading-none text-emerald-600">✓</span>
        ) : null}
        {item.status === 'failed' ? (
          <span className="text-xs font-bold leading-none text-red-600">✕</span>
        ) : null}
        <span
          className={`min-w-0 truncate font-mono text-xs ${
            item.status === 'failed' ? 'text-red-700' : 'text-slate-600'
          }`}
          title={title}
        >
          {item.status === 'running' ? (
            <span className="gradient-flow-text font-medium">{runningLabel(item.tool)}</span>
          ) : (
            title
          )}
        </span>
        {item.status === 'unknown' ? (
          <span className="ml-auto shrink-0 text-[11px] text-slate-400">结果未记录</span>
        ) : null}
      </div>
      {item.status === 'failed' && item.summary ? (
        <div
          className="mt-1 line-clamp-2 whitespace-pre-wrap break-words rounded bg-red-50 px-2 py-1 text-xs text-red-700"
          title={item.summary}
        >
          {item.summary}
        </div>
      ) : null}
    </div>
  );
}
