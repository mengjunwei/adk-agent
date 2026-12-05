import { Streamdown } from 'streamdown';
import type { MessageItem } from '@/state/chat';

export function MessageBubble(props: { item: MessageItem }) {
  const { item } = props;
  if (item.role === 'user') {
    return (
      <div className="flex justify-end py-3">
        <div className="max-w-[80%] whitespace-pre-wrap rounded-2xl bg-brand-500 px-4 py-2 text-white">
          {item.text}
        </div>
      </div>
    );
  }
  return (
    <div className="flex justify-start py-3">
      <div className="w-full max-w-[85%] rounded-2xl border border-slate-200 bg-surface px-4 py-3">
        {item.thinking ? (
          <details className="mb-2 rounded-md bg-slate-50 px-3 py-2 text-xs text-slate-500">
            <summary>思考过程</summary>
            <pre className="mt-1 whitespace-pre-wrap">{item.thinking}</pre>
          </details>
        ) : null}
        <div className="prose prose-sm max-w-none">
          <Streamdown>{item.text}</Streamdown>
        </div>
        {item.streaming ? (
          <span className="ml-1 inline-block h-3 w-2 animate-pulse bg-brand-500" />
        ) : null}
      </div>
    </div>
  );
}
