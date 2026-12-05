import type { ToolCallItem } from '@/state/chat';

/** 工具卡：running 转圈 / ok 显示 summary / failed 红显（回放映射 isError 已对齐）。 */
export function ToolCard(props: { item: ToolCallItem }) {
  const { item } = props;
  return (
    <div className="my-2 rounded-lg border border-slate-200 bg-slate-50 px-4 py-2 text-sm">
      <div className="flex items-center gap-2">
        {item.status === 'running' ? (
          <span className="inline-block h-3 w-3 animate-spin rounded-full border-2 border-slate-400 border-t-transparent" />
        ) : null}
        <span className="font-mono text-xs">{item.tool}</span>
        <span
          className={item.status === 'failed' ? 'text-xs text-red-600' : 'text-xs text-slate-500'}
        >
          {item.status === 'running' ? '执行中…' : item.status === 'ok' ? item.summary : '失败'}
        </span>
      </div>
    </div>
  );
}
