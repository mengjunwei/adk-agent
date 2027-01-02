import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { SubagentSnapshot } from '@/api/types';
import type { TurnHeadItem, UiItem } from '@/state/chat';
import {
  deriveRenderItems,
  formatLiveElapsed,
  formatWorkDuration,
  type RenderItem,
  type SegWrap,
} from '@/utils/chatFlow';
import { AssistantActions, MessageBubble } from '@/components/MessageBubble';
import { ToolCard } from '@/components/ToolCard';
import { ToolCallGroup } from '@/components/ToolCallGroup';
import { AgentRow } from '@/components/AgentRow';
import { ReasoningRow } from '@/components/ReasoningRow';
import { InteractionCard, type RememberRequest } from '@/components/InteractionCard';
import { ArtifactCard } from '@/components/ArtifactCard';
import { TurnArtifactsBar } from '@/components/TurnArtifactsBar';
import { SubagentNamesContext, launchedSubagentIdOf } from '@/utils/subagentRows';
import { parseSubagentNotice } from '@/utils/subagentNotice';
import { useShowReasoning } from '@/prefs';
import { copyText } from '@/utils/clipboard';
import { msg } from '@/feedback';

/** 轮次跳转指令（seq 递增去重——连续点击同一轮次也能重新触发定位+高亮） */
export interface TurnJump {
  msgId: string;
  seq: number;
}

/** 错误展示友好化：剥去消息开头的机器码前缀（如 `agent.loop_guard_stopped: `——
 *  「码 N」已在尾部呈现，正文不再重复黑话）；复制按钮仍取原始全文。 */
function friendlyErrorText(message: string): string {
  return message.replace(/^[a-z_]+(?:\.[a-z_]+)+:\s*/i, '');
}

/** 错误条操作钮（对齐参照实现 Z8 复制/重试子集）：复制写「message（码 code）」
 * 打勾反馈 1.2s；重试 = resume run（空文本恢复——与审批回填恢复链同语义），
 * run 在途置灰防重复。detail 全文展开需 wire 扩展（登记不跟）。 */
function ErrorActions(props: {
  message: string;
  code: number;
  running?: boolean;
  onRetry?: () => void;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copy = async () => {
    const ok = await copyText(`${props.message}（码 ${props.code}）`);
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
    <span className="ml-auto flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        aria-label="复制错误信息"
        data-testid="error-copy-btn"
        data-copied={copied ? 'true' : undefined}
        onClick={copy}
        className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-xs text-[var(--muted)] transition-colors hover:text-[var(--text-h)]"
      >
        {copied ? '已复制' : '复制'}
      </button>
      {props.onRetry ? (
        <button
          type="button"
          aria-label="重试"
          data-testid="error-retry-btn"
          disabled={props.running}
          onClick={props.onRetry}
          className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] px-2 py-0.5 text-xs text-[var(--accent-secondary)] transition-colors hover:bg-[var(--accent-dim)] disabled:cursor-not-allowed disabled:opacity-50"
        >
          重试
        </button>
      ) : null}
    </span>
  );
}

/** 轮次历史展开态注册：segKey（= 轮次头 id）→ 已展开。模块级 Map（虚拟化逐行
 * 重挂不丢）；默认收起——完成的轮次只留状态头 + 最新正文（对齐参照实现
 * v4 轮次单元：中间过程折进「已工作 N 秒 ›」后面）。setExpanded 写回由
 * MessageList 的 onToggleHistory 承担。 */
const expandedSegs = new Map<string, true>();

/** 轮次行外壳（对齐参照实现 TAn section / yAn 段的行距口径）：行距由落位信息
 * 施加——轮次首行 pt-14（section 上沿留白）、末行 pb-5、段内兄弟行 20px
 * （pt-5；相邻工作行 16px、流尾工作状态行 12px 收紧，见函数内口径注释）。
 * 无落位（lead 区/无头旧会话）原样透传——平铺形态零破坏。旧 SegBox 的逐行
 * 假竖线撤除（参照实现轮次内没有竖线分组）。
 * 列宽：用户输入行以外的行挂 content-col（宽屏内容收到 2/3，用户裁定——规则
 * 见 index.css）；用户气泡行不收，仍贴右缘。 */
function TurnRow(props: { wrap?: SegWrap; children: ReactNode }) {
  const w = props.wrap;
  if (!w) return <>{props.children}</>;
  // 行距口径（参照实现盒模型，真机参考帧逐像素校准）：轮次首行 section
  // pt-14；段内兄弟 20px（gap-5 / mt-5）；相邻工作行 16px（work-items 的
  // gap-1 + 上内距 12px）；流尾工作状态行 12px（loading slot mt-3）
  const gap =
    w.gap === 'none' ? 'pt-14' : w.gap === 'work' ? 'pt-4' : w.gap === 'slot' ? 'pt-3' : 'pt-5';
  return (
    <div
      data-testid="turn-row"
      data-segkey={w.segKey}
      data-role={w.role}
      className={`${gap}${w.last ? ' pb-5' : ''}${w.role === 'user' ? '' : ' content-col'}`}
    >
      {props.children}
    </div>
  );
}

/** 实时已工作时长文案（渲染期现算——tick 计数器 state 驱动每秒重渲染；参照
 *  W1t 秒位恒出，中文单位与 formatWorkDuration 同源）。 */
function liveWorkDuration(startedAt: number): string {
  return formatLiveElapsed(Date.now() - startedAt);
}

/** 轮次状态头来源标注的态射（通知续跑轮）：完成✓（绿）/ 失败✗（红）/
 *  取消 ⊘（弱）/ 其余（排队/进行中·灰点）——图标 13px 线性随 currentColor。 */
const HEAD_SOURCE_META: Record<string, { icon: ReactNode; cls: string }> = {
  completed: {
    icon: <path d="M20 6 9 17l-5-5" />,
    cls: 'text-[var(--done)]',
  },
  failed: {
    icon: (
      <>
        <circle cx="12" cy="12" r="10" />
        <path d="m15 9-6 6M9 9l6 6" />
      </>
    ),
    cls: 'text-[var(--error)]',
  },
  cancelled: {
    icon: (
      <>
        <circle cx="12" cy="12" r="10" />
        <path d="m4.9 4.9 14.2 14.2" />
      </>
    ),
    cls: 'text-[var(--muted)]',
  },
};
const HEAD_SOURCE_OTHER = {
  icon: <circle cx="12" cy="12" r="4" fill="currentColor" stroke="none" />,
  cls: 'text-[var(--muted)]',
};

/** 轮次状态头内容（TurnHeadRow 独立头行 / TurnBlock 展开态整体块共用）：
 * 纯时长行「已工作 N 秒」/ 单来源行「✓ 名称 · 已工作 N 秒」/ 同批来源组——
 * 收起合成一行「✓ 名称 等 N 个 · 已工作 N 秒 ›」（用户裁定：三个合成一个；
 * 失败计数标红不丢信号），展开铺成纵向来源堆叠（首行承载折叠开合）。
 * 通知续跑轮带来源标注（来源 = 轮次输入行的子代理通知解析——通知条目行已撤
 * 下消息流，状态变化由活动面板承载；失败 ✗ 标红）。 */
function TurnHeadContent(props: {
  item: TurnHeadItem;
  collapsible: boolean;
  open: boolean;
  onToggle?(): void;
}) {
  const { item } = props;
  const label =
    item.state === 'interrupted'
      ? '已停止'
      : item.state === 'running'
        ? '工作中'
        : item.state === 'awaiting_subagents'
          ? // D-6 派生态：父 run 已结束而段内派发的子任务未收口——诚实呈现
            '子任务运行中'
          : item.state === 'done' && item.durationMs
            ? `已工作 ${formatWorkDuration(item.durationMs)}`
            : '已处理';
  const chevron = props.collapsible ? (
    <svg
      width="16"
      height="16"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-testid="turn-head-chevron"
      className={`size-4 shrink-0 opacity-70 transition-transform duration-200 motion-reduce:transition-none ${
        props.open ? 'rotate-90' : ''
      }`}
    >
      <path d="m9 18 6-6-6-6" />
    </svg>
  ) : null;
  const toggleButton = (body: ReactNode) =>
    props.collapsible ? (
      <button
        type="button"
        aria-expanded={props.open}
        aria-label={props.open ? '收起本轮工作过程' : '展开本轮工作过程'}
        onClick={props.onToggle}
        className="inline-flex max-w-full cursor-pointer items-center gap-2 text-left text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
      >
        {body}
      </button>
    ) : (
      <span className="inline-flex max-w-full items-center gap-2 text-left text-sm text-[var(--muted)]">
        {body}
      </span>
    );
  // 来源行内容（单来源 / 同批组共用）：状态图标 + 名称（正文色）+ 各自时长
  const sourceBody = (name: string, status: string, lineLabel: string, withChevron: boolean) => {
    const meta = HEAD_SOURCE_META[status] ?? HEAD_SOURCE_OTHER;
    return (
      <>
        <span className={`flex shrink-0 items-center gap-1.5 ${meta.cls}`}>
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            {meta.icon}
          </svg>
          <span className="truncate font-normal text-[var(--text)]">{name}</span>
        </span>
        <span className="truncate">· {lineLabel}</span>
        {withChevron ? chevron : null}
      </>
    );
  };
  // 同批来源组：恒为汇总行「✓ N 个子智能体 · 已工作 N 秒 ›」（用户裁定：展开后
  // 的头保持前面那个汇总说法，不铺单个名单——名单在悬停标题与活动面板）。失败
  // 计数标红不丢信号。
  if (item.sources && item.sources.length > 0) {
    const first = item.sources[0];
    const failed = item.sources.filter((s) => s.status === 'failed').length;
    const meta = HEAD_SOURCE_META[first?.status ?? ''] ?? HEAD_SOURCE_OTHER;
    return toggleButton(
      <>
        <span
          className={`flex shrink-0 items-center gap-1.5 ${meta.cls}`}
          title={item.sources.map((s) => s.name).join('、')}
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            {meta.icon}
          </svg>
          <span className="truncate font-normal text-[var(--text)]">
            {item.sources.length} 个子智能体
          </span>
        </span>
        <span className="truncate">· {label}</span>
        {failed > 0 ? <span className="shrink-0 text-[var(--error)]">· 失败 {failed}</span> : null}
        {chevron}
      </>,
    );
  }

  const src = item.source;
  const body = src ? (
    sourceBody(src.name, src.status, label, true)
  ) : (
    <>
      <span className="truncate">{label}</span>
      {chevron}
    </>
  );
  return toggleButton(body);
}

/** 轮次状态头（对齐参照实现 _An）：细线分隔的状态行「已工作 N 秒 ›」——仅轮次
 * 完成后渲染（运行中不出状态头，在途时长由流尾 WorkingRow 承载）；可折叠的头
 * 点击展开/收起折叠历史（chevron 右向、展开态 rotate-90 朝下）；默认展开的段
 * 不可点且不出箭头（参照 onOpenChange 缺席的头）。 */
function TurnHeadRow(props: {
  item: TurnHeadItem;
  collapsible: boolean;
  open: boolean;
  onToggle?(): void;
}) {
  return (
    <div
      className="flex w-full flex-wrap items-center justify-between gap-2 border-b border-[var(--border)]/50 pb-2"
      data-testid="turn-head"
      data-state={props.item.state}
      data-burst={props.item.sources ? String(props.item.sources.length) : undefined}
      data-history-open={props.collapsible ? String(props.open) : undefined}
    >
      <TurnHeadContent {...props} />
    </div>
  );
}

/** 展开态整体块（用户裁定：「这应该是一个整体块」——状态头（时长 / 同批来源
 *  组）与折叠历史合成单个内嵌卡片：来源行在上、细分隔线、工作过程在下，与块
 *  外最终正文一眼分区。块随虚拟化单行承载（高度量测兼容）；块内行复用各单卡
 *  组件（compact=无行距无列宽——统一由块容器承载）。 */
function TurnBlock(props: {
  head: TurnHeadItem;
  rows: RenderItem[];
  collapsible: boolean;
  open: boolean;
  onToggle?(): void;
  interactionBusy?: boolean;
  running?: boolean;
  subagents?: Record<string, SubagentSnapshot>;
  onInteractionDecision?(callId: string, allow: boolean, remember?: RememberRequest): void;
  onInteractionBatchDecision?(allow: boolean): void;
  onInteractionAnswer?(
    callId: string,
    answer: string,
    opts?: { declined?: boolean },
  ): Promise<void>;
  onErrorRetry?: () => void;
  onOpenSubagent?(id: string): void;
}) {
  const singleRow = (r: Extract<RenderItem, { kind: 'single' }>) => {
    const callId = r.item.kind === 'interaction' ? r.item.callId : null;
    return (
      <Row
        item={r.item}
        compact
        busy={props.interactionBusy}
        running={props.running}
        // 交互卡回调装配（callId 寻址——与虚拟层单行同口径）
        onDecision={
          callId && props.onInteractionDecision
            ? (allow, remember) => props.onInteractionDecision?.(callId, allow, remember)
            : undefined
        }
        onBatchDecision={props.onInteractionBatchDecision}
        onAnswer={
          callId && props.onInteractionAnswer
            ? (answer, opts) =>
                props.onInteractionAnswer?.(callId, answer, opts) ?? Promise.resolve()
            : undefined
        }
        onErrorRetry={props.onErrorRetry}
      />
    );
  };
  return (
    <div
      data-testid="turn-block"
      data-state={props.head.state}
      data-burst={props.head.sources ? String(props.head.sources.length) : undefined}
      data-history-open={props.collapsible ? String(props.open) : undefined}
      className="flex flex-col gap-2 rounded-[var(--radius-sm)] border border-[var(--border)]/60 bg-[var(--tool-inset-bg)] px-3 py-2.5"
    >
      <TurnHeadContent
        item={props.head}
        collapsible={props.collapsible}
        open={props.open}
        onToggle={props.onToggle}
      />
      {/* 细分隔线：来源/时长区与工作过程分区 */}
      <div className="border-t border-[var(--border)]/50" aria-hidden="true" />
      {props.rows.map((r) =>
        r.kind === 'toolGroup' ? (
          <ToolCallGroup key={r.key} items={r.items} live={r.live} />
        ) : r.kind === 'agent' ? (
          <AgentRow
            key={r.key}
            item={r.item}
            polls={r.polls}
            snapshot={props.subagents?.[launchedSubagentIdOf(r.item) ?? '']}
            onOpen={
              props.onOpenSubagent && launchedSubagentIdOf(r.item)
                ? () => props.onOpenSubagent?.(launchedSubagentIdOf(r.item) ?? '')
                : undefined
            }
          />
        ) : r.kind === 'single' ? (
          <span key={r.key}>{singleRow(r)}</span>
        ) : null,
      )}
    </div>
  );
}

/** 流尾工作状态行（运行中轮次末尾的「工作中 N 秒」）：纯文字标签 + 等宽小字
 *  弱色的实时时长（用户裁定：不挂加载动画——旋转球与渐变流动效果撤除，保留
 *  实时时长）；整行挂载淡入；1s tick 实时时长；主栏与分屏面板同形态。tick 走
 *  计数器 state——渲染期现算文案，无 effect 内同步 setState）。 */
function WorkingRow(props: { startedAt?: number }) {
  const [, setTick] = useState(0);
  const live = props.startedAt !== undefined;
  useEffect(() => {
    if (!live) return;
    const timer = setInterval(() => setTick((t) => (t + 1) % Number.MAX_SAFE_INTEGER), 1000);
    return () => clearInterval(timer);
  }, [live]);
  const elapsed = live ? liveWorkDuration(props.startedAt as number) : '';
  return (
    <div
      role="status"
      aria-label="加载中"
      className="working-in inline-flex w-fit items-center gap-2 text-sm leading-[1.5]"
      data-testid="turn-working"
    >
      <span className="text-[var(--muted)]" data-testid="turn-working-label">
        工作中
      </span>
      {elapsed ? (
        <span
          aria-hidden="true"
          className="font-mono text-[13px] tabular-nums text-[var(--muted)]"
          data-testid="turn-working-elapsed"
        >
          {elapsed}
        </span>
      ) : null}
    </div>
  );
}

function Row(props: {
  item: UiItem;
  busy?: boolean;
  /** 轮次落位（段内行序/行距——TurnRow 消费；状态头读 collapsible） */
  wrap?: SegWrap;
  /** 本轮折叠历史是否展开（状态头 aria-expanded / chevron 朝向） */
  historyOpen?: boolean;
  /** 紧凑形态（历史块内行）：无行距无列宽——统一由 HistoryBlock 容器承载 */
  compact?: boolean;
  running?: boolean;
  onDecision?(allow: boolean, remember?: RememberRequest): void;
  onBatchDecision?(allow: boolean): void;
  onAnswer?(answer: string, opts?: { declined?: boolean }): Promise<void>;
  onErrorRetry?: () => void;
  /** 折叠历史开合回调（状态头点击——宿主写 expandedSegs+bump） */
  onToggleHistory?(segKey: string): void;
}) {
  const { item } = props;
  if (item.kind === 'message')
    return (
      <MessageBubble
        item={item}
        // 轮次内行：行距全归 TurnRow（本行自身不留白）；助手操作条另由段尾
        // turnActions 行承载；紧凑形态（历史块内）同理
        flush={props.compact || !!props.wrap}
      />
    );
  if (item.kind === 'tool') return <ToolCard item={item} />;
  // 思考行（参照 reasoning 行）：流式「正在思考 <尾行 ticker>」/ 落定「思考 持续了 N 秒」
  if (item.kind === 'reasoning') return <ReasoningRow item={item} />;
  if (item.kind === 'artifact') return <ArtifactCard item={item} />;
  if (item.kind === 'turn_head')
    return (
      <TurnHeadRow
        item={item}
        collapsible={!!props.wrap?.collapsible}
        open={!!props.historyOpen}
        onToggle={props.onToggleHistory ? () => props.onToggleHistory?.(item.id) : undefined}
      />
    );
  if (item.kind === 'interaction') {
    // 交互生命周期卡（ask_user 提问 / shell 审批单卡全生命周期）：pending 交互态
    // 回调贯通提交链路；settled/held/unknown 摘要态纯展示
    return (
      <InteractionCard
        item={item}
        busy={props.busy}
        onDecision={props.onDecision}
        onBatchDecision={props.onBatchDecision}
        onAnswer={props.onAnswer}
      />
    );
  }
  if (item.kind === 'divider') {
    // 居中分隔条（compacted / model_switched——横线 + 文字 + 横线居中）
    const text =
      item.variant === 'compacted'
        ? '💡 对话较长，已自动精简早期内容'
        : `🔄 模型已切换${item.from || item.to ? ` ${item.from ?? '?'} → ${item.to ?? '?'}` : ''}`;
    return (
      <div className="my-1.5 flex w-full select-none items-center gap-2.5">
        <span className="h-px flex-1 bg-[var(--border)]" />
        <span className="whitespace-nowrap text-xs text-[var(--text)]">{text}</span>
        <span className="h-px flex-1 bg-[var(--border)]" />
      </div>
    );
  }
  return (
    <div className="my-1.5 flex w-full max-w-[88%] flex-wrap items-center gap-2 rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
      <span className="min-w-0 flex-1">出错了：{friendlyErrorText(item.envelope.message)}</span>
      <ErrorActions
        message={item.envelope.message}
        code={item.envelope.code}
        running={props.running}
        onRetry={props.onErrorRetry}
      />
    </div>
  );
}

/** 贴底阈值（px）：距流末不足该值视为「贴底」。滚动到底钮 / 上翻断开 / 虚拟器
 *  scrollEndThreshold 三处同源同口径（沿用旧 onScroll near 的 80px）。 */
const STICK_THRESHOLD = 80;

/** 回放装载骨架屏（对齐 SessionSkeleton：顶部流光进度条 + 气泡占位条 +
 * 扫光 + 底部三点提示，错落延迟淡入上浮）。 */
function ListSkeleton() {
  const rows: { side: 'user' | 'assistant'; width: string; tail: string; delay: number }[] = [
    { side: 'user', width: '46%', tail: '60%', delay: 0 },
    { side: 'assistant', width: '72%', tail: '78%', delay: 120 },
    { side: 'user', width: '38%', tail: '55%', delay: 240 },
    { side: 'assistant', width: '66%', tail: '70%', delay: 360 },
    { side: 'assistant', width: '52%', tail: '48%', delay: 480 },
  ];
  return (
    <div className="session-skeleton" data-testid="message-list-skeleton" aria-hidden>
      {/* 顶部细进度条：霓虹流光 */}
      <div className="sk-progress">
        <span className="sk-progress-bar" />
      </div>
      <div className="sk-body">
        {rows.map((row) => (
          <div
            key={`${row.side}-${row.width}`}
            className={`sk-row ${row.side}`}
            style={{ animationDelay: `${row.delay}ms` }}
          >
            <div className="sk-bubble" style={{ width: row.width }}>
              <span className="sk-line" style={{ width: '100%' }} />
              <span className="sk-line" style={{ width: row.tail }} />
            </div>
          </div>
        ))}
      </div>
      <div className="sk-hint">
        <span className="sk-dot" />
        <span className="sk-dot" />
        <span className="sk-dot" />
        正在恢复会话记录…
      </div>
    </div>
  );
}

export function MessageList(props: {
  items: UiItem[];
  loading?: boolean;
  loadFailed?: boolean;
  /** run 在途（末轮运行态——无显式轮次头的流的隐式头推断源；ChatPage 装配
   *  state.running，分屏面板按子代理快照状态） */
  running?: boolean;
  /** 在途起点（ms）：流尾工作状态行的实时计时兜底源（轮次头无 startedAt 时） */
  runningSince?: number;
  interactionBusy?: boolean;
  /** 轮次导航跳转指令（msgId 寻址 → 虚拟行 scrollToIndex 定位 + turn-flash 高亮） */
  turnJump?: TurnJump | null;
  /** 当前轮次上报（滚动跟随：轨道 active 高亮由宿主页承接） */
  onActiveTurnChange?(msgId: string | null): void;
  /** exec 决策回调（callId 寻址 approve 链路由 ChatPage 装配） */
  onInteractionDecision?(callId: string, allow: boolean, remember?: RememberRequest): void;
  /** 变更集批量决策回调（scope=invocation——同轮全部未决一并回填；ChatPage
   *  装配，仅多张待批卡时提供，卡片渲染「本轮全批/本轮全拒」） */
  onInteractionBatchDecision?(allow: boolean): void;
  /** ask 回答回调（callId 寻址 ask-answer 链路由 ChatPage 装配）；opts.declined=
   *  拒绝回答方向（固定文案通道，denied 落定灰显） */
  onInteractionAnswer?(
    callId: string,
    answer: string,
    opts?: { declined?: boolean },
  ): Promise<void>;
  /** run_error 行重试回调（对齐参照实现 Z8：语义=resume run 空文本恢复，与审批
   * 回填恢复链同款；缺省不渲染重试钮——纯历史浏览无运行通道时不误导） */
  onErrorRetry?: () => void;
  /** 子智能体启动行点击回调（入参=子代理实例 id——ChatPage 匹配快照开分屏）；
   *  缺省行只读不可点 */
  onOpenSubagent?(id: string): void;
  /** 子代理快照表（实例 id → 快照；ChatPage 从 state.subagents 注入，分屏面板
   *  不传）：子智能体启动行的实时状态 / 当前动作 / 名称，与通信族行的目标名
   *  数据源——缺席时行面回落回执字段 */
  subagents?: Record<string, SubagentSnapshot>;
  /** 流尾插槽（分屏面板渲染适配批）：渲染在虚拟化消息流末尾、随流滚动——
   * 宿主页（ChatPage）挂活跃聚合胶囊与子代理来源标注条目（"挂消息流尾部"
   * 的字面落位——此前挂在页面根 flex-col 直下，数千字条目把消息区行挤塌
   * 导致分屏面板高度塌缩，真机 01a2589e 实证）。子会话面板实例不传。 */
  footer?: ReactNode;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // 贴底粘滞（升级清单 8）：仅当用户处于底部附近时新内容才自动滚到底——
  // 读历史时不劫持滚动条。jsdom 无布局（scrollHeight 恒 0）→ 距离恒 0 → 默认贴底
  //
  // item 313：旧实现由 onScroll 的几何采样直接改写本标志（near=scrollHeight-
  // scrollTop-clientHeight<80）。但程序化 `scrollTop=scrollHeight` 写入触发的
  // 滚动事件是异步派发的——若派发前内容又长高（图片测高/流式字节/虚拟化测量
  // 补偿），采样读出的落差 >80 → 被误判成「用户上翻」→ 粘滞永久断开，滚动静止
  // 在中间值（QA O1 实证：T4/T7 停在离底 602/816px，须点「滚动到底」钮）。
  // 现改为只认「scrollTop 真的变小（用户上翻）」且已离底 > 阈值的采样才断开：
  // 内容增高 / 虚拟器校正只会让 scrollTop 增大或不变；内容收缩时浏览器钳制
  // scrollTop 后仍然贴底（near=true）不会误断。
  const pinnedRef = useRef(true);
  // 上一拍 scrollTop（上翻方向判定——初始 0，首次程序化落底为增大，不误断）
  const lastScrollTopRef = useRef(0);
  // 贴底状态镜像（state）：滚动到底钮的显示依据（ref 变更不触发重渲染——按钮
  // 显隐必须走 state；同值 setAtBottom 被 React 收敛，滚动高频触发零额外渲染）；
  // 与 pinnedRef 同步翻转（真值 = 用户贴底意图）
  const [atBottom, setAtBottom] = useState(true);
  // 历史展开态写回触发器（expandedSegs Map 是模块级非响应式——点击状态头后 bump
  // 促使派生 memo 重算输出全行；Map 跨重挂存活所以展开态不因虚拟化丢）
  const [expandedTick, setExpandedTick] = useState(0);
  // 展开态集合快照（派生入参 + 状态头朝向的同源读数）
  // eslint-disable-next-line react-hooks/exhaustive-deps -- expandedTick 是展开态写回的重算触发器
  const expandedSet = useMemo(() => new Set(expandedSegs.keys()), [expandedTick]);
  // 折叠历史开合（状态头点击——Map 增删+bump 触发派生重算输出全行）
  const onToggleHistory = useCallback((segKey: string) => {
    if (expandedSegs.has(segKey)) expandedSegs.delete(segKey);
    else expandedSegs.set(segKey, true);
    setExpandedTick((v) => v + 1);
  }, []);
  // turn-flash 高亮行（row.key 寻址）：轮次跳转定位后短暂呼吸高亮即退
  const [flashRow, setFlashRow] = useState<string | null>(null);
  // 悬停所在的轮次（段 key）：段尾操作条随「本轮任意行」悬停显形（参照
  // group-hover/assistant-turn——操作条是轮次容器的末位子项，虚拟化逐行渲染
  // 下跨行 hover 由容器统一追踪）
  const [hoverSeg, setHoverSeg] = useState<string | null>(null);
  // active 轮次上报 rAF 合帧句柄
  const activeRafRef = useRef(0);
  // flash 计时器句柄（连跳时清理上一轮的清除定时）
  const flashTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 「显示思考过程」开关（参照 settings.messageStreamShowReasoning）：关时每轮
  // 只留首条思考行——主栏与分屏面板同口径（纯本地偏好，设置页拨动即时重算）
  const [showReasoning] = useShowReasoning();

  // 子代理实例 id → 状态投影（D-6 轮次头「子任务运行中」派生事实源——快照表
  // 刷新即重算，子任务收敛后头自动回落「已工作」）
  const subagentStatuses = useMemo(
    () => Object.fromEntries(Object.values(props.subagents ?? {}).map((s) => [s.id, s.status])),
    [props.subagents],
  );

  const renderItems = useMemo(
    () =>
      deriveRenderItems(props.items, {
        expandedSegs: expandedSet,
        lastTurnRunning: props.running,
        runningSince: props.runningSince,
        showReasoning,
        subagentStatuses,
      }),
    [props.items, expandedSet, props.running, props.runningSince, showReasoning, subagentStatuses],
  );

  // 子代理实例 id → 名称投影（通信族工具行 / 启动行的目标名数据源——快照表派生）
  const subagentNames = useMemo(
    () => Object.fromEntries(Object.values(props.subagents ?? {}).map((s) => [s.id, s.name])),
    [props.subagents],
  );

  // 消息 id → items 数组下标（origIdx 语义）：msg-{origIdx} 锚的映射来源
  const origIdxMap = useMemo(() => new Map(props.items.map((it, i) => [it.id, i])), [props.items]);

  // 用户轮次在渲染流中的行（renderIndex 升序）：active 追踪与跳转定位的数据源。
  // 子代理通知行不计（导航刻度同样不落通知续跑轮——ChatPage userTurns 同口径）：
  // 读到通知续跑段时 active 仍落在其前的用户轮上，刻度不高亮到不存在的轮次
  const turnRows = useMemo(() => {
    const rows: { renderIndex: number; msgId: string; origIdx: number }[] = [];
    renderItems.forEach((r, i) => {
      if (r.kind !== 'single') return;
      const it = r.item;
      if (it.kind === 'message' && it.role === 'user' && !parseSubagentNotice(it.text)) {
        rows.push({ renderIndex: i, msgId: it.id, origIdx: origIdxMap.get(it.id) ?? 0 });
      }
    });
    return rows;
  }, [renderItems, origIdxMap]);

  // react-hooks v7 将 @tanstack/react-virtual 列入已知不兼容库清单（保守规则、无版本判定）；
  // virtual-core 3.19 起虚拟项已是 stable lazy view，此处按 brief 钦定库使用，禁用该警告
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: renderItems.length,
    getScrollElement: () => parentRef.current,
    // 行高缓存按行 key 存——缺省按下标存：展开/收起折叠历史、实时流插行会让下标
    // 整体错位，已挂载的行节点不重挂（React key 复用、ref 回调不重触发）→ 旧下标的
    // 高度套到新行上，行持久重叠（分屏面板展开历史真机实证：3 处错位不自愈）
    getItemKey: (index) => renderItems[index]?.key ?? index,
    estimateSize: () => 96,
    overscan: 10,
    initialRect: { width: 800, height: 600 }, // jsdom/SSR 下 scrollElement 未量测时的初始视口
    // TanStack Virtual 官方 Chat 模式（anchorTo:'end' + followOnAppend +
    // scrollEndThreshold）：末端锚定——贴底时行高变化（流式正文增高 / 图片与
    // 缩略图测高 / 展开收起 / 虚拟化测量补偿）按尺寸差自动校正滚动位置，追加
    // 新行仅当此前已在末端口径内才跟随；scrollEndThreshold 与本地 STICK_THRESHOLD
    // 同口径。文档：https://tanstack.com/virtual/latest/docs/chat
    anchorTo: 'end',
    followOnAppend: true,
    scrollEndThreshold: STICK_THRESHOLD,
  });

  // 空态判定：在途时不算空——流尾工作状态行（整流无轮次的兜底行）仍要渲染
  // （分屏面板刚打开、子会话事件未到：呈「工作中 N 秒」而非空态引导）
  const itemsEmpty = props.items.length === 0 && !props.running;

  // 滚动槽宽上报（composer 同缘对齐——参照实现 composer 与会话列同列同内缩）：
  // 滚动容器开了 scrollbar-gutter: stable both-edges，消息正文两侧各留一条槽；
  // composer 在容器外读不到这个宽度——量出单侧槽宽写到页面根的 --msg-gutter，
  // 输入区左右内缩 = 16px + 槽宽（overlay 滚动条环境槽宽为 0）。量测走 rAF
  // （渲染提交后）；容器在装载/空态分支后才挂载，按挂载态重跑
  const listMounted = !props.loading && !itemsEmpty;
  useEffect(() => {
    if (!listMounted) return;
    const el = parentRef.current;
    const root = el?.closest<HTMLElement>('.chat-page-root');
    if (!el || !root || typeof requestAnimationFrame !== 'function') return;
    let raf = 0;
    const measure = () => {
      raf = 0;
      root.style.setProperty(
        '--msg-gutter',
        `${Math.max(0, (el.offsetWidth - el.clientWidth) / 2)}px`,
      );
    };
    const schedule = () => {
      if (!raf) raf = requestAnimationFrame(measure);
    };
    schedule();
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(schedule);
      ro.observe(el);
    }
    window.addEventListener('resize', schedule);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      ro?.disconnect();
      window.removeEventListener('resize', schedule);
      root.style.removeProperty('--msg-gutter');
    };
  }, [listMounted]);

  // 首次挂载 / 装载完成（刷新回放、切换会话：骨架屏卸载 → 列表重挂）：一律回到底部
  // 并恢复贴底（官方 Chat 指南：scroll element 挂载后 scrollToEnd）。scrollToEnd 自带
  // 持续校正——首帧按估算高度落位后，后续测量 / 图片测高会继续追到真实流末。
  useLayoutEffect(() => {
    if (!listMounted) return;
    pinnedRef.current = true;
    lastScrollTopRef.current = parentRef.current?.scrollTop ?? 0;
    setAtBottom(true);
    virtualizer.scrollToEnd();
  }, [listMounted, virtualizer]);

  // 贴底跟随：贴底态下任何内容变化（追加新行 / 产物条插入 / 流式正文增高 / 图片与
  // 缩略图加载测高 / 展开收起 / 虚拟化测量补偿）都把视口重新交给虚拟器的
  // scrollToEnd——它会持续校正到测量稳定，而不是像旧实现那样只在一拍里写一次
  // `scrollTop = scrollHeight`（随后布局再变就停在中间值）。读历史（非贴底）不劫持。
  const totalSize = virtualizer.getTotalSize();
  useLayoutEffect(() => {
    if (!pinnedRef.current) return;
    virtualizer.scrollToEnd();
  }, [renderItems, totalSize, virtualizer]);

  // 轮次跳转：msgId → 渲染行 index → scrollToIndex 顶到容器上沿 + turn-flash 1.4s
  //（JS 侧 1.5s 清 class，对齐参考实现时序）；跳转落点确实离底才关闭粘滞防拉回。
  // 短会话（内容不足一屏 max=0 不可滚动）与落点距底 ≤ 阈值时视口仍在贴底窗口内：
  // 不置 atBottom=false——否则 scrollToIndex 写同值 0 不触发 scroll 事件（短会话会
  // 留下常驻幽灵「滚动到底」钮且 pinnedRef 停在 false），落点贴底时也会闪一帧钮。
  useEffect(() => {
    const jump = props.turnJump;
    if (!jump) return;
    const ri = renderItems.findIndex((r) => r.kind === 'single' && r.item.id === jump.msgId);
    if (ri < 0) return;
    const row = renderItems[ri];
    if (!row) return;
    const el = parentRef.current;
    const landing = virtualizer.getOffsetForIndex(ri, 'start')?.[0];
    const maxOffset = el ? el.scrollHeight - el.clientHeight : 0;
    const awayFromBottom =
      maxOffset > 1 && landing !== undefined && maxOffset - landing > STICK_THRESHOLD;
    if (awayFromBottom) {
      pinnedRef.current = false;
      setAtBottom(false);
    } else if (!pinnedRef.current) {
      // 落点已在贴底窗口内（或内容不可滚动）：跳到即重贴，钮不闪现
      pinnedRef.current = true;
      setAtBottom(true);
    }
    virtualizer.scrollToIndex(ri, { align: 'start' });
    setFlashRow(row.key);
    if (flashTimerRef.current) clearTimeout(flashTimerRef.current);
    flashTimerRef.current = setTimeout(() => setFlashRow(null), 1500);
    return () => {
      if (flashTimerRef.current) {
        clearTimeout(flashTimerRef.current);
        flashTimerRef.current = null;
      }
    };
    // 仅按 jump 指令触发：renderItems/virtualizer 引用变化不重触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.turnJump?.seq]);

  // active 轮次追踪（滚动跟随，rAF 合帧）：滚到底取末轮；否则取视口顶行往前
  // 最近的用户轮（对齐参考实现「阅读线」语义——虚拟化下用可见首行代替几何计算）
  const updateActiveTurn = () => {
    const report = props.onActiveTurnChange;
    if (!report) return;
    const vis = virtualizer.getVirtualItems();
    if (!vis.length) return;
    if (pinnedRef.current && turnRows.length > 0) {
      report(turnRows[turnRows.length - 1]?.msgId ?? null);
      return;
    }
    const firstIndex = vis[0]?.index ?? 0;
    let active: (typeof turnRows)[number] | null = null;
    for (const row of turnRows) {
      if (row.renderIndex <= firstIndex) active = row;
      else break;
    }
    report(active ? active.msgId : (turnRows[0]?.msgId ?? null));
  };

  const onScroll = () => {
    const el = parentRef.current;
    if (!el) return;
    const top = el.scrollTop;
    const prevTop = lastScrollTopRef.current;
    lastScrollTopRef.current = top;
    // 贴底几何判定（元素口径，与虚拟器 scrollEndThreshold 同阈值）
    const near = el.scrollHeight - top - el.clientHeight < STICK_THRESHOLD;
    if (near) {
      // 回到贴底窗口内（含内容收缩被浏览器钳制到末端的场景）：重贴
      if (!pinnedRef.current) {
        pinnedRef.current = true;
        setAtBottom(true);
      }
    } else if (pinnedRef.current && top < prevTop - 0.5) {
      // 只有 scrollTop 真的变小（用户上翻 / 跳转离底）才断开粘滞；内容增高与
      // 程序化校正不会让 scrollTop 变小，晚到的滚动事件不再误断
      pinnedRef.current = false;
      setAtBottom(false);
    }
    if (!activeRafRef.current) {
      activeRafRef.current = requestAnimationFrame(() => {
        activeRafRef.current = 0;
        updateActiveTurn();
      });
    }
  };

  // 回底（滚动到底钮点击）：滚到流末 + 恢复贴底粘滞 + 钮随 atBottom 收敛隐没
  const scrollToBottom = () => {
    if (!parentRef.current) return;
    pinnedRef.current = true;
    setAtBottom(true);
    virtualizer.scrollToEnd();
  };

  // 卸载清理：rAF 合帧句柄 + flash 计时器
  useEffect(
    () => () => {
      if (activeRafRef.current) cancelAnimationFrame(activeRafRef.current);
      if (flashTimerRef.current) clearTimeout(flashTimerRef.current);
    },
    [],
  );

  // 装载请求期：骨架屏（items 空白是请求中而非空会话）——全宽区渲染（无居中列，
  // 与消息区同套全宽 padding 语言）
  if (props.loading) {
    return (
      <div className="flex-1 overflow-y-auto bg-[var(--bg)] p-5" data-testid="message-list">
        <ListSkeleton />
        {props.footer ? <div data-testid="message-list-footer">{props.footer}</div> : null}
      </div>
    );
  }
  // 装载失败且无可渲染内容：错误横幅（对齐 run_error 横幅样式）
  if (props.loadFailed && itemsEmpty) {
    return (
      <div className="flex-1 overflow-y-auto bg-[var(--bg)] p-5" data-testid="message-list">
        <div className="my-2 max-w-[88%] rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
          会话历史装载失败，请稍后重试
        </div>
      </div>
    );
  }
  // 空会话空态：品牌时刻——四方格母题置于光晕框中（empty-state 数值同源参考实现）
  if (itemsEmpty) {
    return (
      <div className="flex-1 overflow-y-auto bg-[var(--bg)] p-5" data-testid="message-list">
        <div
          className="flex h-full flex-col items-center justify-center gap-3.5 text-center"
          data-testid="message-list-empty"
        >
          <div className="empty-ornament" aria-hidden="true">
            <svg width="44" height="44" viewBox="0 0 28 28" fill="none">
              <rect x="2" y="2" width="10" height="10" rx="2.5" fill="#7dd3fc" />
              <rect x="16" y="2" width="10" height="10" rx="2.5" fill="#38bdf8" opacity="0.72" />
              <rect x="2" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.5" />
              <rect x="16" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.28" />
            </svg>
          </div>
          <div className="empty-title">开始对话</div>
          <div className="empty-desc">发送第一条消息开始交流</div>
        </div>
        {props.footer ? <div data-testid="message-list-footer">{props.footer}</div> : null}
      </div>
    );
  }

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {/* 会话列（对齐参照实现 v4 时间线：滚动元素 data-v4-timeline-scroll 带
          [scrollbar-gutter:stable_both-edges]——滚动条出现前后内容宽度不跳、
          列居中不偏；桌面端内容左右内缩 16px（v4-conversation-inset，section
          自身 px 归零——参考帧实测：气泡右沿距窗 15px、状态头细线跨满列宽）。
          列宽撑满主栏（用户裁定「主面板默认撑满」——参照列类名的 max-w-6xl
          上限不取）。滚动元素即命名容器（用户气泡 max-w-xl 的容器查询基准
          ——参照 @min-[624px]/conversation） */}
      <div
        ref={parentRef}
        // overflow-anchor:none：关掉浏览器原生滚动锚定——贴底跟随与读历史时的
        // 上移补偿统一由虚拟器（anchorTo:'end'）承担，避免原生锚定与虚拟器的
        // 尺寸校正各加一次 delta 相互叠加（官方 Chat 示例同款设置）
        className="@container/conversation flex-1 overflow-y-auto overflow-x-hidden bg-[var(--bg)] [overflow-anchor:none] [scrollbar-gutter:stable_both-edges]"
        data-testid="message-list"
        onScroll={onScroll}
        // 悬停所在轮次追踪（段尾操作条显形源）：落在任一 turn-row 上取其段 key，
        // 离开滚动区 / 落到无段行（lead 区）清空
        onPointerOver={(e) => {
          const seg =
            e.target instanceof Element
              ? (e.target.closest('[data-segkey]')?.getAttribute('data-segkey') ?? null)
              : null;
          setHoverSeg((prev) => (prev === seg ? prev : seg));
        }}
        onPointerLeave={() => setHoverSeg(null)}
      >
        {/* 子代理名投影上下文：通信族工具行 / 启动行的目标名数据源（免逐层透传） */}
        <SubagentNamesContext.Provider value={subagentNames}>
          <div className="w-full" style={{ height: `${totalSize}px`, position: 'relative' }}>
            {virtualizer.getVirtualItems().map((vi) => {
              const row = renderItems[vi.index];
              if (!row) return null;
              // 交互卡回调装配（callId 寻址键——仅交互项挂提交链路回调）
              const item = row.kind === 'single' ? row.item : null;
              const callId = item && item.kind === 'interaction' ? item.callId : null;
              const decisionCb = props.onInteractionDecision;
              const answerCb = props.onInteractionAnswer;
              // msg-{origIdx} DOM 锚（items 下标语义，对齐参考实现）：仅单行消息项挂载
              const anchorId =
                row.kind === 'single' && row.item.kind === 'message'
                  ? `msg-${origIdxMap.get(row.item.id) ?? 0}`
                  : undefined;
              return (
                <div
                  key={row.key}
                  data-index={vi.index}
                  id={anchorId}
                  className={`px-4${row.key === flashRow ? ' turn-flash' : ''}`}
                  ref={virtualizer.measureElement}
                  style={{
                    position: 'absolute',
                    top: 0,
                    left: 0,
                    width: '100%',
                    transform: `translateY(${vi.start}px)`,
                  }}
                >
                  <TurnRow wrap={row.wrap}>
                    {row.kind === 'turnActions' ? (
                      <AssistantActions item={row.item} visible={hoverSeg === row.wrap?.segKey} />
                    ) : row.kind === 'working' ? (
                      <WorkingRow startedAt={row.startedAt} />
                    ) : row.kind === 'turnArtifacts' ? (
                      <TurnArtifactsBar items={row.items} />
                    ) : row.kind === 'turnBlock' ? (
                      <TurnBlock
                        head={row.head}
                        rows={row.rows}
                        collapsible={!!row.wrap?.collapsible}
                        open={row.wrap ? expandedSet.has(row.wrap.segKey) : false}
                        onToggle={
                          row.wrap?.segKey
                            ? () => onToggleHistory(row.wrap?.segKey ?? '')
                            : undefined
                        }
                        interactionBusy={props.interactionBusy}
                        running={props.running}
                        subagents={props.subagents}
                        onInteractionDecision={props.onInteractionDecision}
                        onInteractionBatchDecision={props.onInteractionBatchDecision}
                        onInteractionAnswer={props.onInteractionAnswer}
                        onErrorRetry={props.onErrorRetry}
                        onOpenSubagent={props.onOpenSubagent}
                      />
                    ) : row.kind === 'agent' ? (
                      // 子智能体启动行（参照 Ggn）：头像 + 名称 + 任务标题 / 实时动作
                      <AgentRow
                        item={row.item}
                        polls={row.polls}
                        snapshot={props.subagents?.[launchedSubagentIdOf(row.item) ?? '']}
                        onOpen={
                          props.onOpenSubagent && launchedSubagentIdOf(row.item)
                            ? () => props.onOpenSubagent?.(launchedSubagentIdOf(row.item) ?? '')
                            : undefined
                        }
                      />
                    ) : row.kind === 'toolGroup' ? (
                      <ToolCallGroup items={row.items} live={row.live} />
                    ) : (
                      <Row
                        item={row.item}
                        wrap={row.wrap}
                        historyOpen={row.wrap ? expandedSet.has(row.wrap.segKey) : undefined}
                        busy={props.interactionBusy}
                        running={props.running}
                        onBatchDecision={props.onInteractionBatchDecision}
                        onDecision={
                          callId && decisionCb
                            ? (allow, remember) => decisionCb(callId, allow, remember)
                            : undefined
                        }
                        onAnswer={
                          callId && answerCb
                            ? (answer, opts) => answerCb(callId, answer, opts)
                            : undefined
                        }
                        onErrorRetry={props.onErrorRetry}
                        onToggleHistory={onToggleHistory}
                      />
                    )}
                  </TurnRow>
                </div>
              );
            })}
          </div>
          <div className="w-full px-4">
            {/* 流尾插槽（宿主页子代理区挂载点）：虚拟化流末尾随流滚动——贴底自动滚
            （scrollTop=scrollHeight）天然覆盖插槽高度 */}
            {props.footer ? <div data-testid="message-list-footer">{props.footer}</div> : null}
          </div>
        </SubagentNamesContext.Provider>
      </div>
      {/* 滚动到底钮（读历史时快速回底）：毛玻璃圆钮悬浮消息区底部中央（滚动容器外
          ——absolute 相对 wrapper 定位，不随内容滚动）；run 在途挂 conic 旋转描边
          （motion-safe 动画 / motion-reduce 静态描边）。形态对齐参照实现 composer
          dock 上方圆钮（rounded-full + border 0.5px + backdrop-blur + soft shadow +
          下箭头 size-4） */}
      {!atBottom ? (
        <button
          type="button"
          aria-label="滚动到底部"
          title="滚动到底部"
          data-testid="scroll-to-bottom"
          data-running={props.running ? 'true' : undefined}
          onClick={scrollToBottom}
          className={`absolute bottom-3 left-1/2 z-10 flex size-9 -translate-x-1/2 cursor-pointer items-center justify-center rounded-full border-[0.5px] border-[var(--border)] bg-[var(--tool-inset-bg)]/85 text-[var(--muted)] shadow-[var(--shadow-sm)] backdrop-blur-md transition-colors hover:text-[var(--text-h)] ${
            props.running
              ? "after:pointer-events-none after:absolute after:-inset-[0.75px] after:rounded-full after:p-px after:content-[''] after:bg-[conic-gradient(transparent_0deg,transparent_90deg,var(--accent)_360deg)] after:[mask-image:linear-gradient(#fff_0_0),linear-gradient(#fff_0_0)] after:[mask-clip:content-box,border-box] after:[mask-composite:exclude] motion-safe:after:animate-[spin_1s_linear_infinite] motion-reduce:after:bg-[var(--accent)]"
              : ''
          }`}
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M12 5v14" />
            <path d="m19 12-7 7-7-7" />
          </svg>
        </button>
      ) : null}
    </div>
  );
}
