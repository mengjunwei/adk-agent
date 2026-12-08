import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Streamdown } from 'streamdown';
import type { MessageAttachment, MessageItem } from '@/state/chat';
import { ThinkingNote } from '@/components/ThinkingNote';
import { SubagentNoticeCard } from '@/components/SubagentNoticeCard';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { splitBoardDigest } from '@/utils/boardDigest';
import { formatSize, isImageAttachment } from '@/utils/attachments';

/**
 * 消息气泡（视觉令牌体系，形态对齐参考实现）：
 * - 用户：右侧冰蓝渐变玻璃底气泡（w-fit + max-w 75% + 右下 4px 小圆角），
 *   正文走 .md-content 排版流；附件区（当轮实时）按图片/文档分流——图片 120px
 *   缩略图点击放大（轻量 lightbox），文档文件胶囊（文件名+大小）；
 * - 助手：弱表面盒（令牌底色/发丝边 + 左下 4px 小圆角，深色下与背景近乎融合、
 *   视觉近裸排版），w-fit + max-w 88%，正文 .md-content 全套排版；
 * - 流式：正文末尾 accent 色块打字光标（.typing）；
 * - thinking 双形态：流式期独立轻量旁注（"正在思考"渐变 + 实时秒数，ThinkingNote）；
 *   完成后并入 assistant 折叠行（chevron + 静态弱文字头 + mono 展开体，r-head/r-body 形态）。
 * 空气泡守卫：text/thinking 全空且非流式不渲染；纯思考流式期只渲染旁注行（无气泡壳）。
 */

/** 完成态思考折叠行（对齐思考卡 r-head/r-body 形态：一行可点击头 + mono 展开体；
 * 头行字重与 hover 提亮同源 r-label，展开体内边距放宽给呼吸感）。
 * chevron 旋转与去 marker 由 .thinking-details 样式承担。 */
function ThinkingDetails(props: { text: string }) {
  return (
    <details className="thinking-details mb-2">
      <summary className="flex w-fit cursor-pointer select-none items-center gap-1.5 rounded-[var(--radius-sm)] px-1 py-0.5 text-xs font-medium text-[var(--muted)] transition-colors duration-150 hover:text-[var(--text)]">
        <span className="td-chevron inline-block text-[10px]">▾</span>
        思考过程
      </summary>
      <pre className="mt-1.5 max-h-[320px] overflow-y-auto whitespace-pre-wrap break-words rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-3.5 py-2.5 font-mono text-xs leading-relaxed text-[var(--muted)]">
        {props.text}
      </pre>
    </details>
  );
}

/** 图片放大查看（轻量模态）：portal 到 body——虚拟滚动行容器带 transform，
 * 行内 fixed 会被该 transform 劫持为定位上下文，必须逃逸出列表层。点击遮罩关闭。 */
function AttachmentLightbox(props: { att: MessageAttachment; onClose(): void }) {
  return createPortal(
    <div
      data-testid="attachment-lightbox"
      className="fixed inset-0 z-50 flex cursor-zoom-out items-center justify-center bg-black/75 p-6"
      onClick={props.onClose}
    >
      <img
        src={props.att.url}
        alt={props.att.name}
        className="max-h-[85vh] max-w-[85vw] cursor-default rounded-[var(--radius)] object-contain shadow-[0_8px_40px_rgba(0,0,0,0.6)]"
        onClick={(e) => e.stopPropagation()}
      />
    </div>,
    document.body,
  );
}

/** 消息复制按钮（hover/键盘聚焦才显现——copy-btn 语言：低调文本钮 + accent 淡底 hover；
 * 绝对定位锚在气泡壳（group relative）内右上，不再飘到整页右缘）。
 * navigator.clipboard 不可用时静默失败（按钮文案短暂变化由「已复制」反馈承担）。 */
function MessageCopyButton(props: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const onCopy = async () => {
    try {
      await navigator.clipboard.writeText(props.text);
      setCopied(true);
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), 1000);
    } catch {
      /* 剪贴板权限不可用：静默（按钮文案不变） */
    }
  };
  return (
    <button
      type="button"
      aria-label="复制消息"
      className="absolute top-1.5 right-1.5 z-10 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-2 py-px text-[11px] font-medium text-[var(--muted)] opacity-0 shadow-[var(--shadow-sm)] transition-all duration-150 group-hover:opacity-100 hover:!border-[var(--accent)] hover:!bg-[var(--accent-dim)] hover:!text-[var(--accent)] focus-visible:opacity-100"
      data-testid="message-copy-btn"
      onClick={onCopy}
    >
      {copied ? '已复制' : '复制'}
    </button>
  );
}

/** 用户气泡附件区：图片 120px 缩略图（点击放大），
 * 文档/文件胶囊（图标+文件名+大小）；无预览 url 的图片降级胶囊渲染。 */
function AttachmentArea(props: { attachments: MessageAttachment[] }) {
  const [zoomed, setZoomed] = useState<MessageAttachment | null>(null);
  return (
    <div className="mb-2 flex flex-wrap gap-2" data-testid="message-attachments">
      {props.attachments.map((att) =>
        att.url && isImageAttachment(att) ? (
          <button
            key={att.id}
            type="button"
            aria-label={`放大查看 ${att.name}`}
            className="cursor-zoom-in overflow-hidden rounded-[var(--radius-sm)] border border-[var(--user-border)] p-0"
            onClick={() => setZoomed(att)}
          >
            <img
              src={att.url}
              alt={att.name}
              className="block h-[120px] w-[120px] object-cover"
            />
          </button>
        ) : (
          <span
            key={att.id}
            className="flex items-center gap-1.5 rounded-full border border-[var(--user-border)] bg-[rgba(255,255,255,0.12)] px-2.5 py-1 text-xs"
            data-testid="attachment-capsule"
          >
            📄 {att.name} {formatSize(att.size)}
          </span>
        ),
      )}
      {zoomed ? <AttachmentLightbox att={zoomed} onClose={() => setZoomed(null)} /> : null}
    </div>
  );
}

export function MessageBubble(props: { item: MessageItem }) {
  const { item } = props;
  // 子代理通知行识别（回放 user 行与实时 SSE user 消息同源收口——本组件是全
  // 部 message 行的唯一渲染路径）：匹配 `[sub-agent ...]` 前缀的生命周期通知
  // 渲染左侧专用状态卡，绝不进右侧用户气泡（智能体间信封过滤）
  if (item.role === 'user') {
    const notice = parseSubagentNotice(item.text);
    if (notice) return <SubagentNoticeCard notice={notice} />;
    // 留言板摘要信封剥离（终验 D-2）：digest 是系统给模型的引导信息（resume 轮
    // board 消费端注入，落库与用户文本无分隔拼接）——照常渲染会以用户口吻气泡
    // 展示且与用户真实消息混排。摘要段渲染为中性系统旁注行，用户原文（剥离后
    // 非空时）照常走右侧气泡
    const { userText, digest } = splitBoardDigest(item.text);
    if (digest) {
      return (
        <div className="flex flex-col items-start gap-1 py-1.5" data-testid="board-digest-note">
          <div className="flex max-w-[88%] items-start gap-1.5 text-xs leading-relaxed text-[var(--muted)]">
            <span aria-hidden="true">📋</span>
            <span className="break-words">{digest}</span>
          </div>
          {userText ? (
            <div className="flex w-full justify-end">
              <div className="group relative w-fit max-w-[75%] rounded-[var(--radius)] border border-[var(--user-border)] bg-[image:var(--user-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--user-text)] [border-bottom-right-radius:4px] [word-break:break-word] [box-shadow:var(--shadow-sm)]">
                <MessageCopyButton text={userText} />
                <div className="md-content md-user whitespace-pre-wrap">
                  <Streamdown>{userText}</Streamdown>
                </div>
              </div>
            </div>
          ) : null}
        </div>
      );
    }
    return (
      <div className="flex justify-end py-2">
        <div className="group relative w-fit max-w-[75%] rounded-[var(--radius)] border border-[var(--user-border)] bg-[image:var(--user-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--user-text)] [border-bottom-right-radius:4px] [word-break:break-word] [box-shadow:var(--shadow-sm)]">
          <MessageCopyButton text={item.text} />
          {item.attachments?.length ? <AttachmentArea attachments={item.attachments} /> : null}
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
      <div className="group relative w-fit max-w-[88%] rounded-[var(--radius)] border border-[var(--assistant-border)] bg-[var(--assistant-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--text)] [border-bottom-left-radius:4px] [box-shadow:var(--shadow-sm),var(--edge-hi)] [word-break:break-word]">
        <MessageCopyButton text={item.text} />
        {/* 正文已出不再挂「正在思考」标签（thinking_delta 已改为正文后思考新建
            独立旁注——本态只剩 text_delta 追加进纯思考 item 的短暂窗口）：正文
            在出即思考已结束，气泡挂走秒标签呈"正文已出还在思考"假活动（真机
            01a2535a 用户实测差评）；思考内容非流式态由 ThinkingDetails 承载 */}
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
