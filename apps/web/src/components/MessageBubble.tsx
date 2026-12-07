import { Streamdown } from 'streamdown';
import type { MessageItem } from '@/state/chat';
import { ThinkingNote } from '@/components/ThinkingNote';

/**
 * 消息气泡（视觉令牌体系，形态对齐参考实现）：
 * - 用户：右侧冰蓝渐变玻璃底气泡（w-fit + max-w 75% + 右下 4px 小圆角），
 *   正文走 .md-content 排版流；
 * - 助手：弱表面盒（令牌底色/发丝边 + 左下 4px 小圆角，深色下与背景近乎融合、
 *   视觉近裸排版），w-fit + max-w 88%，正文 .md-content 全套排版；
 * - 流式：正文末尾 accent 色块打字光标（.typing）；
 * - thinking 双形态：流式期独立轻量旁注（"正在思考"渐变 + 实时秒数，ThinkingNote）；
 *   完成后并入 assistant 折叠行（chevron + 静态弱文字头 + mono 展开体，r-head/r-body 形态）。
 * 空气泡守卫：text/thinking 全空且非流式不渲染；纯思考流式期只渲染旁注行（无气泡壳）。
 */

/** 完成态思考折叠行（对齐思考卡 r-head/r-body 形态：一行可点击头 + mono 展开体；
 * chevron 旋转与去 marker 由 .thinking-details 样式承担）。 */
function ThinkingDetails(props: { text: string }) {
  return (
    <details className="thinking-details mb-2">
      <summary className="flex cursor-pointer select-none items-center gap-1.5 text-xs text-[var(--muted)]">
        <span className="td-chevron inline-block text-[10px]">▾</span>
        思考过程
      </summary>
      <pre className="mt-1 max-h-[320px] overflow-y-auto whitespace-pre-wrap break-words rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-3 py-2 font-mono text-xs leading-relaxed text-[var(--muted)]">
        {props.text}
      </pre>
    </details>
  );
}

export function MessageBubble(props: { item: MessageItem }) {
  const { item } = props;
  if (item.role === 'user') {
    return (
      <div className="flex justify-end py-2">
        <div className="w-fit max-w-[75%] rounded-[var(--radius)] border border-[var(--user-border)] bg-[image:var(--user-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--user-text)] [border-bottom-right-radius:4px] [word-break:break-word] [box-shadow:var(--shadow-sm)]">
          <div className="md-content md-user whitespace-pre-wrap">
            <Streamdown>{item.text}</Streamdown>
          </div>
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
    <div className="flex justify-start py-2">
      <div className="w-fit max-w-[88%] rounded-[var(--radius)] border border-[var(--assistant-border)] bg-[var(--assistant-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--text)] [border-bottom-left-radius:4px] [box-shadow:var(--shadow-sm),var(--edge-hi)] [word-break:break-word]">
        {item.streaming && item.thinking ? (
          <div className="mb-2">
            <ThinkingNote text={item.thinking} />
          </div>
        ) : null}
        {!item.streaming && item.thinking ? <ThinkingDetails text={item.thinking} /> : null}
        {item.text ? (
          <div className="md-content">
            <Streamdown>{item.text}</Streamdown>
          </div>
        ) : null}
        {item.streaming ? <span className="typing" /> : null}
      </div>
    </div>
  );
}
