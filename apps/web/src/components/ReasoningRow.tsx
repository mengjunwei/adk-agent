import { useEffect, useRef, useState } from 'react';
import type { ReasoningItem } from '@/state/chat';
import { RollingText } from '@/components/RollingText';
import { Icon, ICON_BRAIN, ICON_CHEVRON_RIGHT } from '@/components/icons';
import { lastReasoningLine, reasoningDurationText } from '@/utils/reasoning';

/**
 * 思考行展开态记忆（模块级 Set 按行 id——ToolCard expandedCards 同款机制）：
 * 虚拟化卸载重挂后 useState 归零，展开→滚动→滚回不再重新收起。
 */
const expandedRows = new Set<string>();

/** 清空思考行展开态记忆（ChatPage 会话切换/卸载 cleanup 调用；测试隔离同用）。 */
export function resetReasoningExpandMemo(): void {
  expandedRows.clear();
}

/** 流式思考已持续时长（ms）——渲染期现算（tick 计数器 state 驱动每秒重渲染；参照
 *  wOn 的 1s tick）。 */
function liveElapsedMs(startedAt: number): number {
  return Math.max(0, Date.now() - startedAt);
}

/**
 * 思考行（对齐参照实现 reasoning 行 Zkn/wOn/AOn/jOn）——轮次里的独立工作行：
 * - 流式收起态：「正在思考」渐变流动标签 + 末行 ticker（尾行跟随：滚到最新一端、
 *   溢出时左右 16px 渐隐；行切换竖向滚动——RollingText）；
 * - 流式展开态：「思考 持续了 N 秒」实时计时 + 全文滚动盒；
 * - 落定：「思考 持续了 N 秒」（时长未知「持续了几秒」），点击展开看全文；
 *   思考行持久留在时间线里（不随完成消失）。
 * preview：摘要组头的活动行镜像态——不可点、无 chevron、ticker 不自行滚动
 * （滚动由外层摘要组承担——参照 pC 预览上下文下 ST enabled:!pC）。
 * inGroup：摘要组体内——隐藏前导图标（组头图标已承载）、去左侧竖线缩进。
 */
export function ReasoningRow(props: { item: ReasoningItem; inGroup?: boolean; preview?: boolean }) {
  const { item } = props;
  const streaming = !!item.streaming;
  const [open, setOpen] = useState(() => expandedRows.has(item.id));
  const interactive = !props.preview && !!item.text;
  // 流式展开态的实时计时（参照 wOn 的 1s tick——仅展开时走表，收起态由 ticker 承载活动感）
  const ticking = streaming && open && item.startedAt !== undefined;
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!ticking) return;
    const timer = setInterval(() => setTick((t) => (t + 1) % Number.MAX_SAFE_INTEGER), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  const durationMs = streaming
    ? item.startedAt !== undefined
      ? liveElapsedMs(item.startedAt)
      : undefined
    : item.durationMs;
  // 流式收起态取尾行做 ticker（参照 AOn：isStreaming && !isOpen ? DOn(text) : null）
  const line = streaming && !open && item.text ? lastReasoningLine(item.text) : null;
  const lineText = line?.text;

  // ticker 尾行跟随：每次文本变化 / 尺寸变化滚到最新一端，并量测是否溢出
  // （溢出才挂双侧渐隐 mask——静态 mask 会误伤短行）
  const tickerRef = useRef<HTMLSpanElement>(null);
  const [overflow, setOverflow] = useState(false);
  useEffect(() => {
    const el = tickerRef.current;
    if (!el || lineText === undefined) return;
    const sync = () => {
      el.scrollLeft = el.scrollWidth;
      setOverflow(el.scrollWidth > el.clientWidth + 1);
    };
    // 量测走 rAF（渲染提交后布局稳定再量——setState 不落 effect 同步路径）
    const raf = requestAnimationFrame(sync);
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(() => {
        el.scrollLeft = el.scrollWidth;
        setOverflow(el.scrollWidth > el.clientWidth + 1);
      });
      ro.observe(el);
    }
    return () => {
      cancelAnimationFrame(raf);
      ro?.disconnect();
    };
  }, [lineText, open]);

  // 全文滚动盒自跟随：流式增长自动跟到底，用户上滚即停
  const bodyRef = useRef<HTMLDivElement>(null);
  const followRef = useRef(true);
  useEffect(() => {
    const el = bodyRef.current;
    if (el && followRef.current) el.scrollTop = el.scrollHeight;
  }, [item.text, open]);

  // 流式且尚无文本：不渲染（参照 Zkn 的 streaming && !text 守卫）
  if (!item.text) return null;

  const toggleOpen = () =>
    setOpen((v) => {
      if (v) expandedRows.delete(item.id);
      else expandedRows.add(item.id);
      return !v;
    });
  const showTicker = line !== null;
  return (
    <div
      className="flex w-full min-w-0 flex-col"
      data-testid="reasoning-row"
      data-state={streaming ? 'streaming' : 'complete'}
      data-open={open ? 'true' : undefined}
    >
      <div
        role={interactive ? 'button' : undefined}
        tabIndex={interactive ? 0 : undefined}
        aria-expanded={interactive ? open : undefined}
        aria-label={interactive ? (open ? '收起思考过程' : '展开思考过程') : undefined}
        data-testid="reasoning-head"
        onClick={interactive ? toggleOpen : undefined}
        onKeyDown={
          interactive
            ? (e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  toggleOpen();
                }
              }
            : undefined
        }
        className={`group/reasoning summary-hover-text inline-flex max-w-full min-w-0 items-center gap-2 self-start text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]${
          interactive ? ' cursor-pointer' : ' pointer-events-none'
        }`}
      >
        {props.inGroup ? null : (
          <span
            data-summary-leading-icon=""
            className="size-4 shrink-0 text-[var(--muted)] transition-colors group-hover/reasoning:text-[var(--text)]"
          >
            <Icon size={16}>{ICON_BRAIN}</Icon>
          </span>
        )}
        <span
          data-testid="reasoning-label"
          data-reasoning-label=""
          className={`shrink-0 whitespace-nowrap ${showTicker ? 'gradient-text' : 'text-[var(--muted)]'}`}
        >
          {showTicker ? '正在思考' : '思考'}
        </span>
        {line ? (
          <span
            ref={tickerRef}
            data-testid="reasoning-ticker"
            data-reasoning-streaming-line=""
            data-reasoning-streaming-roll=""
            data-reasoning-streaming-mask={overflow ? 'both' : 'none'}
            className={`min-w-0 flex-1 overflow-hidden whitespace-nowrap text-[var(--muted-light)]${
              overflow ? ' reasoning-stream-mask' : ''
            }`}
          >
            <RollingText
              contentKey={`reasoning-line:${line.key}`}
              contentRefreshVersion={line.text}
              enabled={!props.preview}
              clip={false}
            >
              <span className="inline-block min-w-max" data-reasoning-streaming-text="">
                {line.text}
              </span>
            </RollingText>
          </span>
        ) : (
          <span
            data-testid="reasoning-duration"
            className="shrink-0 whitespace-nowrap font-normal text-[var(--muted-light)]"
          >
            {reasoningDurationText(durationMs)}
          </span>
        )}
        {interactive ? (
          <Icon
            testId="reasoning-chevron"
            className={`size-4 shrink-0 text-[var(--muted)] transition-opacity transition-transform duration-200 motion-reduce:transition-none${
              open
                ? ' rotate-90 opacity-100'
                : ' opacity-0 group-hover/reasoning:opacity-100 group-focus-visible/reasoning:opacity-100'
            }`}
          >
            {ICON_CHEVRON_RIGHT}
          </Icon>
        ) : null}
      </div>
      {open && interactive ? (
        <div className="pt-3" data-reasoning-content="">
          <div
            ref={bodyRef}
            data-testid="reasoning-body"
            onScroll={(e) => {
              const el = e.currentTarget;
              followRef.current = el.scrollTop >= el.scrollHeight - el.clientHeight - 4;
            }}
            className={`max-h-60 space-y-2 overflow-auto text-sm leading-5 text-[var(--muted-light)]${
              props.inGroup ? '' : ' ml-2 border-l border-[var(--border)] pl-3.5'
            }`}
          >
            <div className="min-w-0 whitespace-pre-wrap break-words">{item.text}</div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
