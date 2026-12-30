import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Markdown } from '@/components/markdown';
import type { MessageAttachment, MessageItem } from '@/state/chat';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { splitBoardInjected, type BoardEnvelope } from '@/utils/boardDigest';
import { Icon, ICON_MAIL } from '@/components/icons';
import { downloadNameOf, formatSize, isImageAttachment } from '@/utils/attachments';
import { normalizeStreamingNewlines } from '@/utils/markdown';
import { copyText } from '@/utils/clipboard';
import { msg } from '@/feedback';

/**
 * 消息行（对齐参照实现 v4 会话时间线的行渲染——用户行 Kkn/dz、助手行 Xkn）：
 * - 用户：`group/user-row flex flex-col items-end` 右对齐列——气泡 `w-fit`、
 *   容器 ≥624px 时 `max-w-xl`（参照 @min-[624px]/conversation:max-w-xl，窄栏
 *   如分屏面板占满）、`rounded-xl`、`px-4 py-3`、表面淡底无描边（参照
 *   [data-v4-user-input-bubble] 的 user-message-bubble 令牌 + border-width 0）；
 *   长正文走 GOt 同规格钳制（ClampedText）；
 * - 助手：**裸排版**（参照 `w-full text-ui-base`——无气泡壳无描边，正文直接排
 *   消息列），高度**不钳制**（参照实现只钳用户气泡 GOt；助手中间正文靠轮次
 *   折叠历史消化，最新正文恒全量），列宽走 content-col（宽屏收到 2/3、窄栏
 *   撑满——用户裁定；轮次内由 TurnRow 挂）；
 * - 操作条在正文**下方**流内（参照 YU：`mt-1` + 行 hover / 聚焦显形——不覆盖
 *   正文），复制打勾反馈 1.2s；助手行末位带时刻（参照 Ykn）；
 * - 正文 Markdown 走 components/markdown（参照 tW 同套组件覆写：代码块
 *   「换行 + 复制」、表格工具条、无行号/下载/限高）；
 * - 附件区在气泡上方右对齐列（参照 `mb-2 flex max-w-xl flex-col items-end`）：
 *   图片 120px 缩略图点击放大（轻量 lightbox），文档文件胶囊（文件名+大小）；
 * - 流式：无打字光标（参照 Xkn：animated:!1 / isAnimating:!1）——新生词由
 *   streamingReveal 逐词浮现；
 * - thinking 不在本组件渲染：思考是时间线的独立行（state 的 ReasoningItem →
 *   ReasoningRow），排在正文行之前（参照实现 reasoning 行）。
 * 空行守卫：无正文不渲染（流式空正文同）。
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

/** 留言板来信行（参照 ZCode chat.message.mailbox.from「来自 {sessionId} 的新消息」
 *  + 来源徽标 PNn 的弱色说明行形态）：信封图标 + 投递目标（频道名）+ 灰描述单行
 *  截断，title 带信封全文；点击展开预览全文（≤1KB，可多行——截断行读不全）。
 *  排布 = icon + 名称 + 灰描述独立行，无气泡壳。 */
function BoardEntryRow(props: { envelope: BoardEnvelope }) {
  const { envelope } = props;
  const [open, setOpen] = useState(false);
  const preview = envelope.preview.trim();
  const desc = `来自 ${envelope.author} 的${envelope.kind === 'board' ? '新消息' : '回复'}：${
    preview.split(/\r?\n/)[0] ?? ''
  }`;
  return (
    <div className="my-0.5" data-testid="board-entry-row" data-kind={envelope.kind}>
      <button
        type="button"
        aria-expanded={open}
        aria-label={open ? '收起来信' : '展开来信'}
        title={open ? undefined : envelope.raw}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full min-w-0 cursor-pointer items-center gap-2 rounded-[var(--radius-sm)] px-1 py-1 text-left hover:bg-[var(--hover-bg,rgba(0,0,0,0.03))]"
      >
        <span className="flex shrink-0 items-center text-[var(--accent)]">
          <Icon size={14}>{ICON_MAIL}</Icon>
        </span>
        <span className="shrink-0 font-medium text-[var(--accent)]">{envelope.target}</span>
        <span className="min-w-0 truncate text-[var(--muted-light)]">{desc}</span>
      </button>
      {open ? (
        <div
          data-testid="board-entry-body"
          className="ml-1 mt-1 whitespace-pre-wrap break-words rounded-[var(--radius-sm)] border border-[var(--border)]/60 bg-[var(--tool-inset-bg)] px-3 py-2 text-sm leading-normal text-[var(--text)]"
        >
          {preview || '（空消息）'}
        </div>
      ) : null}
    </div>
  );
}

/** 长正文钳制容器（对齐参照实现 GOt 组件代码级同规格）：收起态 maxHeight
 * 120px + 底部渐隐遮罩（70% 处淡出）+ 居中圆钮（rounded-full 页面底色
 * 实心 bg-background + backdrop-blur-sm）；实测 scrollHeight——超 121px 才出展开钮（矮内容不出钮）；
 * 展开态 maxHeight=实测全高（参照 WOt 同款）+ duration-300 ease-out 双向平滑
 * 过渡，钮移至下方全宽文案切换「收起」。应用户裁定：assistant 长正文默认
 * 钳制（非流式在途），流式期全文直出（打字机连续性优先）。
 *
 * **单一稳定 DOM 树**（参照 GOt 同构——闪屏根修留档，2026-12-09 真机埋点实证）：
 * 外层 relative 壳恒在，ref 节点自始至终是同一个 DOM 节点；收起/展开/出钮
 * 与否只改该节点的 style/className 与壳内钮的增减，树形永不切换。实测口径
 * 与钳制态互为独立——overflow-hidden 下 scrollHeight 仍是内容自然高，与
 * maxHeight 压到多少无关。旧实现在「不钳制/钳制」时返回两棵不同形状的树
 *（裸 md-content ↔ 壳+ref 节点+钮），而两棵树的根同为 <div> 被 React 复用
 * 为同一节点：ResizeObserver 一直盯着它，裸树时它是内容本身（scrollHeight=
 * 全文高→该钳）→ 切包装树后它变成 120px 外壳（scrollHeight=120→不该钳）→
 * 切回……零交互下逐帧自持振荡（分屏面板 8s 内 3388 次 DOM 突变，左右两栏
 * 同闪；即 dev 日志里的 ResizeObserver loop 告警）。 */
const CLAMP_BASE_PX = 120;
const CLAMP_TOLERANCE_PX = 1;
function isClampWorthy(h: number): boolean {
  return h > CLAMP_BASE_PX + CLAMP_TOLERANCE_PX;
}
/** maxHeight 口径（参照实现 WOt 同款）：展开态=实测全高（下限 120px），收起态
 * 120px。实测值由 ResizeObserver 持续跟踪（容器变宽变窄即重测）——不存在
 * 过期测量压不住实际高的叠压（展开态改 none 的旧权宜随之撤回，过渡得以双向
 * 动画）。 */
function clampMaxHeight(expanded: boolean, measured: number): string {
  return `${expanded ? Math.max(measured, CLAMP_BASE_PX) : CLAMP_BASE_PX}px`;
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
  /** 紧凑行高（用户气泡：1.5，见 Markdown dense） */
  dense?: boolean;
}) {
  const { text, streaming = false, rowId } = props;
  const contentRef = useRef<HTMLDivElement | null>(null);
  const innerRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);
  // 实测全高（参照 o）——展开态 maxHeight 的数据源，ResizeObserver 持续跟踪
  const [measured, setMeasured] = useState(CLAMP_BASE_PX);
  // 是否超钳制阈（参照 c）——展开钮显隐的唯一依据
  const [clampable, setClampable] = useState(false);
  // 展开态归属：记展开时刻的行与文本（参照 GOt「文本/行切换强制收起」语义
  // ——useEffect(()=>{d(!1)},[t,n])）。state 存归属而非布尔：键变即自然失效，
  // 渲染期派生，零 effect（react-hooks/set-state-in-effect 纪律）
  const [expandedFor, setExpandedFor] = useState<{ rowId?: string; text: string } | null>(null);
  const expanded =
    !streaming && expandedFor !== null && expandedFor.rowId === rowId && expandedFor.text === text;
  // 实测（参照 GOt 同款：ResizeObserver + rAF 合帧 + resize 兜底；依赖含
  // expanded——展开态不判钳制、收起后重判，闭包取到最新态）。挂载/文本切换/
  // 流式收尾的首测同步跑（useLayoutEffect）：钳制与遮罩/钮同一帧落定，不出现
  // 「先裁 120px、下一帧才出遮罩」的闪帧。流式在途全文直出——不测不观察
  //（逐帧文本增长期零 RO 重挂开销），收尾时依赖变化重跑即测。
  useLayoutEffect(() => {
    if (streaming) return;
    const el = contentRef.current;
    if (!el) return;
    const measure = () => {
      const h = el.scrollHeight;
      setMeasured((prev) => (prev === h ? prev : h));
      if (!expanded) {
        const next = isClampWorthy(h);
        setClampable((prev) => (prev === next ? prev : next));
      }
    };
    // 合帧闸（参照同款）：同步置哨兵防重入，帧回调清哨兵后量
    const schedule = () => {
      if (rafRef.current !== null) return;
      rafRef.current = -1;
      const id = window.requestAnimationFrame(() => {
        rafRef.current = null;
        measure();
      });
      if (rafRef.current !== null) rafRef.current = id;
    };
    measure();
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(schedule);
      ro.observe(el);
      // 内容层一并观察（参照 GOt 只盯壳的盲区补齐）：展开态被 maxHeight 封顶后，
      // 图片后加载/字体替换/异步渲染块让内容自然高变了而壳盒不变——只盯壳
      // 不报，实测值过期=展开态底部被静默裁掉（真机实证 +300px 被裁 300px）。
      // 内容层自身不限高，其盒即自然高——树形稳定保证它恒在
      if (innerRef.current) ro.observe(innerRef.current);
    } else {
      window.addEventListener('resize', schedule);
    }
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', schedule);
      if (rafRef.current !== null && rafRef.current >= 0)
        window.cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    };
  }, [text, expanded, streaming, rowId]);
  const label = expanded ? '收起' : '展开';
  return (
    <div className="relative min-w-0 flex-1" data-testid={props.testId}>
      {/* 钳制内容：恒为同一 ref 节点——收起态 maxHeight 120px + 渐隐遮罩，
          展开态实测全高；流式在途不限高 */}
      <div
        ref={contentRef}
        style={{ maxHeight: streaming ? 'none' : clampMaxHeight(expanded, measured) }}
        className={`min-w-0 overflow-hidden whitespace-pre-wrap break-words transition-[max-height] duration-300 ease-out motion-reduce:transition-none ${
          !expanded && clampable
            ? '[mask-image:linear-gradient(to_bottom,black_0%,black_70%,transparent_100%)] [-webkit-mask-image:linear-gradient(to_bottom,black_0%,black_70%,transparent_100%)]'
            : ''
        }`}
      >
        <div ref={innerRef} className={props.contentClass ?? 'md-content'}>
          <Markdown streaming={streaming} dense={props.dense}>
            {normalizeStreamingNewlines(text)}
          </Markdown>
        </div>
      </div>
      {/* 展开钮：仅超阈内容出（参照实现 GOt 的 c 条件渲染——矮内容/流式在途
          不出钮）；收起态居中悬浮底部，展开态移至下方全宽（文案「收起」）——
          参照实现 GOt 同位同交互。钮的增减只是壳内子节点变化，ref 节点不动 */}
      {clampable && !streaming ? (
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
            onClick={() => setExpandedFor(expanded ? null : { rowId, text })}
            className="flex size-7 cursor-pointer items-center justify-center rounded-full border border-[var(--border)] bg-[var(--bg)] text-[var(--muted)] shadow-sm backdrop-blur-sm transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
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
      ) : null}
    </div>
  );
}

/** /api/files/{id} Bearer 字节拉取（回放轻引用共用通道——ArtifactCard 同款形态）：
 * !ok（属主墙 403 / 不存在 404 / 能力缺席 4501 等）统一抛出，调用方各自落降级态。 */
async function fetchFile(fileId: string): Promise<Response> {
  const { tokenStore } = await import('@/auth/tokenStore');
  const token = tokenStore.accessToken;
  const res = await fetch(`/api/files/${fileId}`, {
    headers: token ? { Authorization: `Bearer ${token}` } : undefined,
  });
  if (!res.ok) throw new Error(`GET /api/files/${fileId} → ${res.status}`);
  return res;
}

/** 回放附件图片（期B B2 轻引用路径）：fileId 锚无本地 objectURL——经
 * /api/files/{id} Bearer fetch 重建 blob objectURL（ArtifactCard 同款通道），
 * 组件卸载 revoke 防泄漏。加载期渲染占位胶囊，失败回落纯展示胶囊（刷新回放
 * 图片气泡修复的主渲染面）。 */
function FetchedImageAttachment(props: {
  att: MessageAttachment;
  onZoom(att: MessageAttachment): void;
}) {
  const { att } = props;
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    // 常量捕获（窄化不入闭包——att.fileId 属性访问在 async 闭包内不收窄）
    const fileId = att.fileId;
    if (!fileId) return;
    let alive = true;
    void (async () => {
      try {
        const res = await fetchFile(fileId);
        const blob = await res.blob();
        if (alive) setUrl(URL.createObjectURL(blob));
      } catch {
        if (alive) setFailed(true);
      }
    })();
    return () => {
      alive = false;
    };
  }, [att.fileId]);
  useEffect(
    () => () => {
      if (url) URL.revokeObjectURL(url);
    },
    [url],
  );
  if (url) {
    return (
      <button
        type="button"
        aria-label={`放大查看 ${att.name}`}
        className="cursor-zoom-in overflow-hidden rounded-[var(--radius-sm)] border border-[var(--border)] p-0"
        onClick={() => props.onZoom({ ...att, url })}
      >
        <img
          src={url}
          alt={att.name}
          className="block h-[120px] w-[120px] object-cover transition-transform duration-200 hover:scale-[1.03]"
          data-testid="replay-attachment-image"
        />
      </button>
    );
  }
  return (
    <span
      className="flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--text)]"
      data-testid="attachment-capsule"
    >
      {failed ? `🖼 ${att.name}（预览不可用）` : `🖼 ${att.name} 加载中…`}
    </span>
  );
}

/** 回放非图附件下载胶囊（item 272 G2 前端面——B 方案：前端拿字节直出、不新增
 * 端点形态）：点击经 /api/files/{id}（Bearer）拉字节 → Blob → a[download] 触发
 * 保存。下载名回退链：Content-Disposition filename* → filename → `file-{id}`
 * （Backend G5 同批补响应头，缺席窗口由回退链兜底；解析见 utils/attachments
 * filenameFromDisposition）。无 fileId 锚的存量行不入此分支（纯展示胶囊不变
 * ——登记限制仅新行生效）。不预取：胶囊常驻回放列表，挂载即拉字节会对每个
 * PDF/zip 静默整包下载——字节只在用户点击时取。 */
function ReplayFileAttachment(props: { att: MessageAttachment }) {
  const { att } = props;
  const fileId = att.fileId;
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const download = async () => {
    if (!fileId || busy) return;
    setBusy(true);
    try {
      const res = await fetchFile(fileId);
      const blob = await res.blob();
      const name = downloadNameOf(res.headers.get('content-disposition'), fileId);
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      // 点击同帧 revoke 会与下载起始抢跑（浏览器时序差异）——延迟释放
      window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
      setFailed(false);
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };
  const label = `📄 ${att.name} ${formatSize(att.size)}${
    busy ? '（下载中…）' : failed ? '（下载失败·点击重试）' : ''
  }`;
  return (
    <button
      type="button"
      aria-label={`下载 ${att.name}`}
      title={`下载 ${att.name}`}
      data-testid="replay-attachment-download"
      data-failed={failed || undefined}
      disabled={busy}
      onClick={() => void download()}
      className="flex cursor-pointer items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--text)] transition-colors hover:bg-[var(--hover)] disabled:cursor-wait"
    >
      {label}
    </button>
  );
}

/** 用户气泡附件区：图片 120px 缩略图（hover 微放大 + 点击放大），
 * 文档/文件胶囊（图标+文件名+大小；当轮有本地 objectURL 时包 <a download>
 * 可取回原文件——审计 P3 #23 对齐参考实现）。回放路径（fileId 轻引用、无本地
 * objectURL）：图片走 FetchedImageAttachment 惰性加载（期B B2 回放修复，lightbox
 * 与实时态同款）；非图走 ReplayFileAttachment 下载胶囊（item 272 G2——字节
 * 点击时直出）。无锚存量行维持纯展示胶囊（登记限制仅新行生效）。 */
function AttachmentArea(props: { attachments: MessageAttachment[] }) {
  const [zoomed, setZoomed] = useState<MessageAttachment | null>(null);
  return (
    <div
      className="mb-2 flex w-fit max-w-full flex-col items-end gap-2 @min-[624px]/conversation:max-w-xl"
      data-testid="message-attachments"
    >
      {props.attachments.map((att) =>
        att.url && isImageAttachment(att) ? (
          <button
            key={att.id}
            type="button"
            aria-label={`放大查看 ${att.name}`}
            className="cursor-zoom-in overflow-hidden rounded-[var(--radius-sm)] border border-[var(--border)] p-0"
            onClick={() => setZoomed(att)}
          >
            <img
              src={att.url}
              alt={att.name}
              className="block h-[120px] w-[120px] object-cover transition-transform duration-200 hover:scale-[1.03]"
            />
          </button>
        ) : !att.url && att.fileId && isImageAttachment(att) ? (
          <FetchedImageAttachment key={att.id} att={att} onZoom={setZoomed} />
        ) : !att.url && att.fileId ? (
          <ReplayFileAttachment key={att.id} att={att} />
        ) : att.url ? (
          <a
            key={att.id}
            href={att.url}
            download={att.name}
            className="flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--text)] transition-colors hover:bg-[var(--hover)]"
            data-testid="attachment-capsule"
            title={`下载 ${att.name}`}
          >
            📄 {att.name} {formatSize(att.size)}
          </a>
        ) : (
          <span
            key={att.id}
            className="flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--text)]"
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

/** 时刻的小时位（参照 Akn）：12 小时制 locale（h11/h12）取 numeric，其余
 * （h23/h24）取 2-digit——zh-CN 落「09:05」而非「9:05」。结果只随 locale 变，
 * 模块级缓存。 */
let hourOptionCache: 'numeric' | '2-digit' | null = null;
function messageHourOption(locale: string): 'numeric' | '2-digit' {
  if (hourOptionCache) return hourOptionCache;
  try {
    const cycle = new Intl.DateTimeFormat(locale, { hour: 'numeric' }).resolvedOptions().hourCycle;
    hourOptionCache = cycle === 'h11' || cycle === 'h12' ? 'numeric' : '2-digit';
  } catch {
    hourOptionCache = '2-digit';
  }
  return hourOptionCache;
}

/** 消息时刻文案（对齐参照实现 Ikn）：今天只显时刻；昨天「昨天 {time}」；同年
 * 月/日 + 时刻；跨年 年/月/日 + 时刻（zh-CN Intl 格式同源）。无效时刻返回空串
 * （操作条不出时间——实时流式消息落库前无时刻）。 */
export function formatMessageTime(iso: string | undefined): string {
  if (!iso) return '';
  const time = Date.parse(iso);
  if (!Number.isFinite(time) || time <= 0) return '';
  const date = new Date(time);
  const now = new Date();
  if (Number.isNaN(date.getTime()) || Number.isNaN(now.getTime())) return '';
  const sameDay = (a: Date, b: Date) =>
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate();
  const fmt = (opts: Intl.DateTimeFormatOptions) =>
    new Intl.DateTimeFormat('zh-CN', { hourCycle: 'h23', ...opts }).format(date);
  const hour = messageHourOption('zh-CN');
  const clock = fmt({ hour, minute: '2-digit' });
  if (sameDay(date, now)) return clock;
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (sameDay(date, yesterday)) return `昨天 ${clock}`;
  return date.getFullYear() === now.getFullYear()
    ? fmt({ month: 'numeric', day: 'numeric', hour, minute: '2-digit' })
    : fmt({ year: 'numeric', month: 'numeric', day: 'numeric', hour, minute: '2-digit' });
}

/** 行内操作条（对齐参照实现 YU 工具条）：正文下方一行图标钮 + 行 hover /
 *  键盘聚焦时显形（opacity 过渡——占位恒在流内，显隐不挤动布局；此前复制钮
 *  绝对定位盖在气泡右上角是布局硬伤，参照实现的钮在正文下方）。轮次内的
 *  助手操作条不走这里——是轮次段尾独立行（AssistantActions）。 */
function RowActions(props: { align: 'start' | 'end'; children: ReactNode }) {
  return (
    <div
      data-testid="message-actions"
      className={`mt-1 flex items-center gap-1 opacity-0 transition-opacity duration-150 focus-within:opacity-100 group-hover/row:opacity-100 ${
        props.align === 'end' ? 'justify-end' : ''
      }`}
    >
      {props.children}
    </div>
  );
}

/** 消息复制钮（对齐参照实现 Hkn 复制钮子集）：图标 size-3.5，点击写剪贴板
 * 正文 + 打勾反馈 1.2s。 */
function CopyButton(props: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copy = async () => {
    const ok = await copyText(props.text);
    if (!ok) {
      msg.error('复制失败，请手动复制');
      return;
    }
    msg.success('已复制');
    setCopied(true);
    if (timerRef.current) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => setCopied(false), 1200);
  };
  return (
    <button
      type="button"
      aria-label="复制消息"
      title="复制"
      data-testid="msg-copy-btn"
      data-copied={copied ? 'true' : undefined}
      onClick={copy}
      className="flex size-6 cursor-pointer items-center justify-center rounded-[var(--radius-sm)] text-[var(--muted)] transition-colors hover:bg-[var(--hover)] hover:text-[var(--text)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
    >
      {copied ? (
        <svg
          width="14"
          height="14"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
          className="text-[var(--done)]"
          data-icon="check"
          aria-hidden="true"
        >
          <path d="M20 6 9 17l-5-5" />
        </svg>
      ) : (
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
        >
          <rect width="14" height="14" x="8" y="8" rx="2" />
          <path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" />
        </svg>
      )}
    </button>
  );
}

export function MessageBubble(props: {
  item: MessageItem;
  /** 轮次内行（行距由宿主 MessageList 的 TurnRow 施加——本行自身不带上下
   *  留白；助手操作条另由段尾 turnActions 行承载）；缺省（lead 区 / 旧会话
   *  平铺）保留 py-2 旧行距与行内操作条 */
  flush?: boolean;
}) {
  const { item } = props;
  const pad = props.flush ? '' : ' py-2';
  // 子代理通知行不在消息流渲染（用户裁定：通知改面板方案——状态/时长/停止由
  // 活动面板的子智能体目录承载；通知续跑轮的消息流形态 = 带来源标注的状态头
  // （「✓ 名称 · 已工作 N 秒」）+ 回答）。派生层 chatFlow flowRows 已整行滤除——
  // 此处再守一层：任何路径把通知行送进本组件都不出气泡（实时乐观用户消息是
  // 输入原文，永不匹配前缀）
  if (item.role === 'user') {
    if (!item.streaming && parseSubagentNotice(item.text)) return null;
    // 留言板注入内容剥离（终验 D-2 / 来信行裁定）：每轮 run 前 board 消费端把系统
    // 文本注入本轮 user turn（落库与用户文本同列）——用户没有说过这些。
    // ① digest 引导行只剥不显：实时气泡是用户输入原文（无此行），回放渲染成旁注
    //    会多出一块实时没有的内容；工具引导对用户零信息（参照实现无此元素）。
    //    纯摘要行（本轮无用户发言）不出任何内容——派生层整行滤除（chatFlow）；
    // ② 来信信封剥出气泡，渲染成气泡下方的来信行（BoardEntryRow）：别的会话发来
    //    的消息混在用户气泡里，读起来像用户自己说的。
    const injected = splitBoardInjected(item.text);
    const hasInjected = injected.digest !== null || injected.envelopes.length > 0;
    // 无注入内容时回落原文（不 trim——用户输入原样）
    const userText = hasInjected ? injected.userText : item.text;
    const hasBubble = userText.trim().length > 0 || !!item.streaming;
    const letters = injected.envelopes;
    if (!hasBubble && letters.length === 0) return null;
    return (
      <div
        className={`group/row flex flex-col items-end${pad}`}
        data-testid="message-user"
        data-role="user"
      >
        {/* 附件区：气泡上方右对齐列（参照 Kkn 附件块 mb-2 flex max-w-xl
            flex-col items-end gap-2）——当轮有本地 objectURL 时可下载 */}
        {item.attachments?.length ? <AttachmentArea attachments={item.attachments} /> : null}
        {/* 用户气泡（参照 dz）：w-fit + 容器查询 max-w-xl + rounded-xl + px-4
            py-3，表面淡底（--user-bubble 令牌）无描边；长正文 GOt 同规格钳制
            （用户裁定：默认几行+展开看全部——子代理 task 数千字刷屏实证） */}
        {hasBubble ? (
          <div
            data-testid="user-bubble"
            className="flex w-fit max-w-full flex-col gap-2 rounded-[var(--radius)] bg-[var(--user-bubble)] px-4 py-3 text-sm leading-normal text-[var(--text)] @min-[624px]/conversation:max-w-xl"
          >
            <ClampedText
              text={userText}
              streaming={item.streaming}
              rowId={item.id}
              contentClass="md-content md-user whitespace-pre-wrap"
              // 行高 1.5（参照气泡是纯文本行：单行气泡 45px = 上下 12px + 21px）
              dense
            />
          </div>
        ) : null}
        {/* 操作条在气泡下方（参照 YU）：hover 显形 */}
        {!item.streaming && userText.trim() ? (
          <RowActions align="end">
            <CopyButton text={userText} />
          </RowActions>
        ) : null}
        {/* 来信行（参照 PNn 来源徽标排在输入内容下方）：self-stretch 脱离容器的
            右对齐（items-end）；壳挂 content-col 收进 2/3 列（用户行位——TurnRow
            不挂，同通知条目行口径，见 index.css）。无气泡（本轮只有来信）时来信行
            即整行 */}
        {letters.length > 0 ? (
          <div className={`self-stretch${hasBubble ? ' pt-0.5' : ''}`}>
            <div className="content-col">
              {letters.map((envelope, n) => (
                <BoardEntryRow key={`${n}:${envelope.raw}`} envelope={envelope} />
              ))}
            </div>
          </div>
        ) : null}
      </div>
    );
  }
  // 空行守卫：无正文不渲染（思考是时间线里的独立思考行——chatFlow 派生，本
  // 组件不承载思考呈现）。流式空正文（GOAL 协议前缀待定期的隐藏帧）同样不出
  // 内容——参照实现无打字光标，空正文行没有任何可呈现的东西
  if (!item.text) return null;
  // 操作条时刻（参照 Ykn 末位时刻行——仅完成态挂，随操作条 hover 显形）
  const time = item.streaming ? '' : formatMessageTime(item.timestamp);
  // 行内操作条：只有轮次外的平铺行（lead 区 / 旧会话）保留（每条完成正文下
  // 挂、mt-1）；轮次内的操作条是段尾 turnActions 行（参照 Ykn 是轮次容器的
  // 末位子项——中间正文是 work item 不挂，参照 hideAssistantActions）
  const showActions = !item.streaming && !!item.text && !props.flush;
  return (
    <div className={`group/row${pad}`} data-testid="message-assistant" data-role="assistant">
      {/* 助手正文裸排版（参照 Xkn：`w-full text-ui-base` + data-conversation-
          selectable——无气泡壳无描边；此前的卡片壳是偏离参照的硬凑）。
          不钳制高度（参照实现助手正文不走 GOt——只用户气泡钳；中间正文由轮次
          折叠历史消化，最新正文恒全量）。列宽：轮次内由 TurnRow 挂 content-col
          （宽屏内容收到 2/3，用户裁定，见 index.css），这里只给轮次外的平铺行
          挂——同一规则不嵌套挂两层。助手正文统一过流式换行规整（审计 P2） */}
      <div
        data-conversation-selectable
        className={`${props.flush ? '' : 'content-col'} w-full text-sm text-[var(--text)]`}
      >
        {/* 流式在途不挂打字光标（参照 Xkn：animated:!1 / isAnimating:!1——新生
            词由 streamingReveal 逐词浮现承载推进感）。此前在块级 Markdown 根之后
            追加 inline-block 光标会独占一行：每条流式正文下方多出一行空白
            （~20px），流尾「工作中」行被顶离正文 */}
        <div className="md-content" data-testid="assistant-body">
          <Markdown streaming={!!item.streaming}>{normalizeStreamingNewlines(item.text)}</Markdown>
        </div>
      </div>
      {/* 操作条在正文下方（参照 Ykn）：完成态才挂——流式在途正文未定不提供
          半截复制 */}
      {showActions ? (
        <RowActions align="start">
          <CopyButton text={item.text} />
          {time ? (
            <span
              className="select-none text-xs text-[var(--muted)]"
              data-testid="msg-time"
              title={time}
            >
              {time}
            </span>
          ) : null}
        </RowActions>
      ) : null}
    </div>
  );
}

/** 轮次操作条（参照 Ykn：轮次容器的末位子项，吃 section 的 gap-5——由
 *  MessageList 作为段尾 turnActions 行渲染）：最新助手正文的复制钮 + 时刻；
 *  随轮次 hover 显形（参照 group-hover/assistant-turn——悬停本轮任意行都出，
 *  显隐由宿主 visible 注入；键盘聚焦同样显形）。 */
export function AssistantActions(props: { item: MessageItem; visible?: boolean }) {
  const time = formatMessageTime(props.item.timestamp);
  return (
    <div
      data-testid="turn-actions"
      className={`flex items-center gap-1 transition-opacity duration-150 focus-within:opacity-100 ${
        props.visible ? 'opacity-100' : 'opacity-0'
      }`}
    >
      <CopyButton text={props.item.text} />
      {time ? (
        <span
          className="select-none text-xs text-[var(--muted)]"
          data-testid="msg-time"
          title={time}
        >
          {time}
        </span>
      ) : null}
    </div>
  );
}
