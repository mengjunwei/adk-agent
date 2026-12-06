import { Streamdown } from 'streamdown';
import type { MessageItem } from '@/state/chat';
import { ThinkingNote } from '@/components/ThinkingNote';

/**
 * 消息气泡。thinking 双形态（对齐 cortex 语义）：
 * - 流式期：独立轻量旁注（"正在思考"渐变 + 实时秒数，ThinkingNote），仅流式期存活；
 * - 完成后：并入 assistant 气泡 details（现状保留）。
 * 空气泡守卫：text/thinking 全空且非流式不渲染（回放空 assistant 气泡修掉）；
 * 纯思考流式期（text 空）只渲染旁注行——不再套气泡壳产生空框。
 */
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
  // 纯思考流式期：独立旁注行（无气泡壳——空气泡修复）
  if (item.streaming && item.thinking && !item.text) {
    return (
      <div className="flex justify-start py-2">
        <ThinkingNote text={item.thinking} />
      </div>
    );
  }
  // 空气泡守卫：非流式且无正文（有 thinking 走下方 details 卡，全空不渲染）
  if (!item.streaming && !item.text && !item.thinking) return null;
  return (
    <div className="flex justify-start py-3">
      <div className="w-full max-w-[85%] rounded-2xl border border-slate-200 bg-surface px-4 py-3">
        {item.streaming && item.thinking ? (
          <div className="mb-2">
            <ThinkingNote text={item.thinking} />
          </div>
        ) : null}
        {!item.streaming && item.thinking ? (
          <details className="mb-2 rounded-md bg-slate-50 px-3 py-2 text-xs text-slate-500">
            <summary>思考过程</summary>
            <pre className="mt-1 whitespace-pre-wrap">{item.thinking}</pre>
          </details>
        ) : null}
        {item.text ? (
          <div className="prose prose-sm max-w-none">
            <Streamdown>{item.text}</Streamdown>
          </div>
        ) : null}
        {item.streaming ? (
          <span className="ml-1 inline-block h-3 w-2 animate-pulse bg-brand-500" />
        ) : null}
      </div>
    </div>
  );
}
