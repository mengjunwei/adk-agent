import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Streamdown } from 'streamdown';
import type { MessageAttachment, MessageItem } from '@/state/chat';
import { ThinkingNote } from '@/components/ThinkingNote';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { splitBoardDigest } from '@/utils/boardDigest';
import type { SubagentNotice } from '@/utils/subagentNotice';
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

/** 子代理行式条目（参照实现形态——正文流内嵌独立行）：状态图标（终态✓/失败错误/
 * 运行旋转/排队灰点）+ 子代理名（着色）+ 任务描述（灰字 truncate，title 悬浮全文）。
 * 无气泡壳无 border——直接排消息流（参照实现形态：icon + 名称 + 灰描述）。 */
function SubagentEntryRow(props: {
  notice: SubagentNotice;
  onOpenSubagentEntry?(notice: SubagentNotice): void;
}) {
  const { notice } = props;
  const meta =
    SUBAGENT_STATUS_META[notice.status] ?? { icon: null as React.ReactNode | null, cls: 'text-[var(--muted)]' };
  const desc = notice.body.trim().split(/\r?\n/)[0] || notice.name;
  const clickable = Boolean(props.onOpenSubagentEntry);
  return (
    <div
      className={`my-0.5 flex min-w-0 items-center gap-2 py-0.5${clickable ? ' cursor-pointer rounded-[var(--radius-sm)] px-1 py-1 hover:bg-[var(--hover-bg,rgba(0,0,0,0.03))]' : ''}`}
      data-testid="subagent-entry-row"
      title={notice.body.trim()}
      onClick={clickable ? () => props.onOpenSubagentEntry?.(notice) : undefined}
      role={clickable ? 'button' : undefined}
      tabIndex={clickable ? 0 : undefined}
      onKeyDown={
        clickable
          ? (e) => {
              if (e.key === 'Enter' || e.key === ' ') props.onOpenSubagentEntry?.(notice);
            }
          : undefined
      }
    >
      {meta.icon ? (
        <span className={`flex shrink-0 items-center ${meta.cls}`}>{meta.icon}</span>
      ) : (
        <span aria-hidden className={`size-2 shrink-0 rounded-full ${meta.cls}`} />
      )}
      <span className={`shrink-0 font-medium ${meta.cls}`}>{notice.name}</span>
      <span className="min-w-0 truncate text-[var(--muted-light)]">{desc}</span>
    </div>
  );
}

/** 子代理行状态元数据（图标元素 + 着色；SubagentNoticeCard 退役后的单源）。 */
const SUBAGENT_STATUS_META: Record<
  string,
  { icon: React.ReactNode | null; cls: string }
> = {
  started: {
    icon: (
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" className="animate-spin" aria-hidden="true">
        <path d="M21 12a9 9 0 1 1-6.219-8.56" />
      </svg>
    ),
    cls: 'text-[var(--doing)]',
  },
  running: {
    icon: (
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" className="animate-spin" aria-hidden="true">
        <path d="M21 12a9 9 0 1 1-6.219-8.56" />
      </svg>
    ),
    cls: 'text-[var(--doing)]',
  },
  queued: { icon: null, cls: 'bg-[var(--muted)] text-[var(--muted)]' },
  completed: {
    icon: (
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d="M20 6 9 17l-5-5" />
      </svg>
    ),
    cls: 'text-[var(--done)]',
  },
  failed: {
    icon: (
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <circle cx="12" cy="12" r="10" />
        <path d="m15 9-6 6" />
        <path d="m9 9 6 6" />
      </svg>
    ),
    cls: 'text-[var(--error)]',
  },
  cancelled: { icon: null, cls: 'bg-[var(--muted)] text-[var(--muted)]' },
};

/** 长正文钳制容器（对齐参照实现 GOt 组件代码级同规格）：收起态 maxHeight
 * 120px + 底部渐隐遮罩（70% 处淡出）+ 居中圆钮（rounded-full bg-background
 * backdrop-blur-sm）；ResizeObserver + rAF 实测 scrollHeight——超 121px 才
 * 出展开钮（矮内容不出钮）；展开态 maxHeight=实测全高 + duration-300 ease-out
 * 平滑展开，钮移至下方全宽文案切换「收起」。应用户裁定：assistant 长正文
 * 默认钳制（非流式在途），流式期全文直出（打字机连续性优先）。 */
const CLAMP_BASE_PX = 120;
const CLAMP_TOLERANCE_PX = 1;
function isClampWorthy(h: number): boolean {
  return h > CLAMP_BASE_PX + CLAMP_TOLERANCE_PX;
}
function clampHeight(expanded: boolean): string {
  // 展开态不限高（max-height none 语义）——实测值随容器宽度变化过期
  //（换行增多后旧测量压不住实际高，相邻内容叠压真机实证），展开即完全展开。
  return expanded ? 'none' : `${CLAMP_BASE_PX}px`;
}
function ClampedText(props: {
  text: string;
  streaming?: boolean;
  testId?: string;
  /** 实例区分键（参照实现 rowId 语义——行/内容切换强制重测+收起展开态，
   *  防分屏面板复用组件实例时旧测量/旧展开态残留叠压） */
  rowId?: string;
  /** 排版变体（assistant 默认排版流 / user 浅蓝气泡排版流——正文类串由调用方
   *  传入，钳制容器只管高度与遮罩） */
  contentClass?: string;
}) {
  const contentRef = useRef<HTMLDivElement | null>(null);
  const [overflow, setOverflow] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const rafRef = useRef<number | null>(null);
  // 实测 scrollHeight（ResizeObserver + rAF 合帧——参照实现同款；text/流式态
  // 变化即重测）
  useEffect(() => {
    const el = contentRef.current;
    if (!el) return;
    const measure = () => {
      const raf = window.requestAnimationFrame(() => {
        rafRef.current = null;
        const h = el.scrollHeight;
        setOverflow(isClampWorthy(h));
      });
      rafRef.current = raf;
    };
    measure();
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(measure);
      ro.observe(el);
    }
    window.addEventListener('resize', measure);
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', measure);
      if (rafRef.current !== null && rafRef.current >= 0) window.cancelAnimationFrame(rafRef.current);
    };
  }, [props.text, props.streaming, props.rowId]);
  // 文本/实例切换强制收回展开态（参照实现 GOt：useEffect(()=>{d(!1)},[t,n])——
  // 防行切换残留展开态叠压）
  useEffect(() => {
    setExpanded(false);
  }, [props.text, props.rowId]);
  const label = expanded ? '收起' : '展开';
  // 流式在途：全文直出不钳制（打字机连续性优先）；矮内容（overflow false）
  // 也全文直出不出钮
  if (props.streaming || !overflow) {
    return (
      <div className={props.contentClass ?? 'md-content'} ref={contentRef} data-testid={props.testId}>
        <Streamdown>{normalizeStreamingNewlines(props.text)}</Streamdown>
      </div>
    );
  }
  return (
    <div className="relative min-w-0 flex-1" data-testid={props.testId}>
      {/* 钳制内容：收起态 maxHeight 120px + 渐隐遮罩；展开态实测全高 */}
      <div
        ref={contentRef}
        style={{ maxHeight: clampHeight(expanded) }}
        className={`min-w-0 overflow-hidden whitespace-pre-wrap break-words transition-[max-height] duration-300 ease-out motion-reduce:transition-none ${
          !expanded
            ? '[mask-image:linear-gradient(to_bottom,black_0%,black_70%,transparent_100%)] [-webkit-mask-image:linear-gradient(to_bottom,black_0%,black_70%,transparent_100%)]'
            : ''
        }`}
      >
        <div className={props.contentClass ?? 'md-content'}>
          <Streamdown>{normalizeStreamingNewlines(props.text)}</Streamdown>
        </div>
      </div>
      {/* 展开钮：收起态居中悬浮底部；展开态移至下方全宽（文案「收起」）——
          参照实现 GOt 同位同交互 */}
      <div
        className={`flex items-center justify-center ${
          expanded ? 'w-full pt-2' : 'absolute inset-x-0 bottom-0 mx-auto'
        }`}
      >
        <button
          type="button"
          aria-label={label}
          aria-expanded={expanded}
          title={label}
          onClick={() => setExpanded((v) => !v)}
          className="flex size-7 cursor-pointer items-center justify-center rounded-full border border-[var(--border)] bg-[var(--card)] text-[var(--muted)] shadow-sm backdrop-blur-sm transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            className={`transition-transform duration-300 ${expanded ? 'rotate-180' : ''}`}
          >
            <path d="m6 9 6 6 6-6" />
          </svg>
        </button>
      </div>
    </div>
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

/** 消息 hover 复制钮（对齐参照实现 Z4 复制子集）：行 hover 显操作条——气泡右上
 * 角小钮（opacity-0 → group-hover/focus-within 显形），点击写剪贴板正文 +
 * 打勾反馈 1.2s。流式在途不挂（正文未定不提供半截复制）。 */
function CopyButton(props: { text: string; align?: 'end' | 'start' }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copy = () => {
    void navigator.clipboard?.writeText(props.text).then(() => {
      setCopied(true);
      if (timerRef.current) clearTimeout(timerRef.current);
      timerRef.current = setTimeout(() => setCopied(false), 1200);
    });
  };
  return (
    <button
      type="button"
      aria-label="复制消息"
      title="复制"
      data-testid="msg-copy-btn"
      data-copied={copied ? 'true' : undefined}
      onClick={copy}
      className={`absolute top-1.5 z-10 flex h-6 w-6 cursor-pointer items-center justify-center rounded-full border border-[var(--border)] bg-[var(--bg)]/90 text-[11px] leading-none text-[var(--muted)] opacity-0 shadow-[var(--shadow-sm)] transition-opacity duration-150 hover:text-[var(--text-h)] focus-visible:opacity-100 group-hover:opacity-100 ${
        props.align === 'start' ? 'left-1.5' : 'right-1.5'
      }`}
    >
      {copied ? (
        <span className="text-[var(--done)]">✓</span>
      ) : (
        <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect width="14" height="14" x="8" y="8" rx="2" />
          <path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" />
        </svg>
      )}
    </button>
  );
}

export function MessageBubble(props: {
  item: MessageItem;
  /** 子代理行式条目点击回调（notice 入参——ChatPage 按 runId 匹配快照开分屏）；
   *  缺省只读 */
  onOpenSubagentEntry?(notice: SubagentNotice): void;
}) {
  const { item } = props;
  // 子代理通知行（回放 user 行与实时 SSE user 消息同源收口——本组件是全部
  // message 行的唯一渲染路径）：胶囊组重构批裁定——通知行不再出独立卡（
  // SubagentNoticeCard 退役），父会话消息流子代理呈现 = 纯胶囊组（composer
  // 上沿 activity 胶囊统计承载）；通知行聚合为胶囊统计的计数源
  //（utils/subagentNotice noticeStatsOf），渲染层整行归隐（数据层保留）
  if (item.role === 'user') {
    // 子代理通知行 → 行式条目（参照实现形态：图标+蓝名+灰描述独立行，嵌正文流
    // 无气泡壳——用户裁定对齐；胶囊批曾整行归隐，回归为轻量行式）
    const subNotice = parseSubagentNotice(item.text);
    if (subNotice) {
      return <SubagentEntryRow notice={subNotice} onOpenSubagentEntry={props.onOpenSubagentEntry} />;
    }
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
                <CopyButton text={userText} />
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
            {!item.streaming ? <CopyButton text={item.text} /> : null}
            {item.attachments?.length ? <AttachmentArea attachments={item.attachments} /> : null}
          {/* 超长正文钳制（用户裁定：默认几行+展开看全部——子代理 task 数千字
              刷屏实证；短文本实测不足不出展开钮，零破坏） */}
          <ClampedText
            text={item.text}
            streaming={item.streaming}
            rowId={item.id}
            contentClass="md-content md-user whitespace-pre-wrap"
          />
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
        {/* assistant 长正文钳制（对齐参照实现 GOt 同规格——应用户裁定）：非
            流式且实测超高（>121px）时钳 120px+渐隐遮罩+居中展开钮；流式期
            全文直出（打字机连续性优先） */}
        {item.text ? (
          <ClampedText text={item.text} streaming={item.streaming} rowId={item.id} testId="assistant-body" />
        ) : null}
        {/* hover 复制钮（Z4 复制子集）：完成态才挂——流式在途正文未定不提供半截复制 */}
        {!item.streaming && item.text ? <CopyButton text={item.text} /> : null}
        {item.streaming ? <span className="typing" /> : null}
      </div>
    </div>
  );
}
