import { useState } from 'react';
import { createPortal } from 'react-dom';
import { Streamdown } from 'streamdown';
import type { MessageAttachment, MessageItem } from '@/state/chat';
import { ThinkingNote } from '@/components/ThinkingNote';
import { SubagentNoticeCard } from '@/components/SubagentNoticeCard';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { splitBoardDigest } from '@/utils/boardDigest';
import { formatSize, isImageAttachment } from '@/utils/attachments';
import { normalizeStreamingNewlines } from '@/utils/markdown';

/**
 * 消息气泡（视觉令牌体系，形态对齐参考实现）：
 * - 用户：右侧冰蓝渐变玻璃底气泡（w-fit + max-w 75% + 右下 4px 小圆角），
 *   正文走 .md-content 排版流；附件区（当轮实时）按图片/文档分流——图片 120px
 *   缩略图点击放大（轻量 lightbox），文档文件胶囊（文件名+大小）；
 * - 助手：弱表面盒（令牌底色/发丝边 + 左下 4px 小圆角，深色下与背景近乎融合、
 *   视觉近裸排版），w-fit + max-w 88%，正文 .md-content 全套排版；
 * - 流式：正文末尾 accent 色块打字光标（.typing）；
 * - thinking 单形态（对齐参照实现"思考只在流式期存活"）：流式期独立轻量旁注
 *   （"正在思考"渐变 + 实时秒数，ThinkingNote），完成后即消失不进历史——
 *   多轮工具循环每轮都带思考折叠行拆成 N 张卡是视觉噪声（用户实测差评）。
 *   思考数据保留在 item.thinking（数据层资产，展示层按需恢复）。
 * 空气泡守卫：非流式无正文不渲染；纯思考流式期只渲染旁注行（无气泡壳）。
 */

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

/** 用户气泡附件区：图片 120px 缩略图（hover 微放大 + 点击放大），
 * 文档/文件胶囊（图标+文件名+大小；当轮有本地 objectURL 时包 <a download>
 * 可取回原文件——审计 P3 #23 对齐参考实现；回放无 url 维持纯展示，登记限制）。 */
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
              className="block h-[120px] w-[120px] object-cover transition-transform duration-200 hover:scale-[1.03]"
            />
          </button>
        ) : att.url ? (
          <a
            key={att.id}
            href={att.url}
            download={att.name}
            className="flex items-center gap-1.5 rounded-full border border-[var(--user-border)] bg-[rgba(255,255,255,0.12)] px-2.5 py-1 text-xs transition-colors hover:bg-[rgba(255,255,255,0.2)]"
            data-testid="attachment-capsule"
            title={`下载 ${att.name}`}
          >
            📄 {att.name} {formatSize(att.size)}
          </a>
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
  // 空气泡守卫：无正文不渲染（思考数据保留在 item 上但不再渲染历史思考卡——
  // 对齐参照实现"思考只在流式期存活"形态：多轮工具循环里每轮都带思考折叠行
  // 拆成 N 张卡是视觉噪声（用户实测差评），完成后思考即消失，历史流只有正文）
  if (!item.streaming && !item.text) return null;
  return (
    <div className="flex justify-start py-2">
      <div className="group relative w-fit max-w-[88%] rounded-[var(--radius)] border border-[var(--assistant-border)] bg-[var(--assistant-bg)] px-[18px] py-[14px] text-sm leading-[1.8] text-[var(--text)] [border-bottom-left-radius:4px] [box-shadow:var(--shadow-sm),var(--edge-hi)] [word-break:break-word]">
        {/* 历史思考卡全面撤除（对齐参照实现"思考只在流式期存活"——流式期
            ThinkingNote 旁注已承载思考呈现，完成后即消失；带正文的轮次同样
            不再挂折叠行，N 轮循环的重复标签噪声终结）。思考数据保留在
            item.thinking（回放/导出可用的数据层资产，展示层按需恢复） */}
        {/* 助手正文统一过流式换行规整（审计 P2）：模型 token 间夹带的 \n 会
            逐字断行——连续普通正文行合并（CJK 直连/英文补空格），Markdown 结构
            保留。流式与回放同口径（落库整轮文本含流式期夹带的 \n，历史不规整
            会同款断行）；用户气泡正文不过（用户自己敲的换行是真实意图） */}
        {item.text ? (
          <div className="md-content">
            <Streamdown>{normalizeStreamingNewlines(item.text)}</Streamdown>
          </div>
        ) : null}
        {item.streaming ? <span className="typing" /> : null}
      </div>
    </div>
  );
}
