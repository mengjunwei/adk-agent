import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { UiItem } from '@/state/chat';
import { deriveRenderItems, formatWorkDuration, type RenderItem, type SegWrap } from '@/utils/chatFlow';
import { MessageBubble } from '@/components/MessageBubble';
import { ToolCard } from '@/components/ToolCard';
import { ToolCallGroup } from '@/components/ToolCallGroup';
import { SubagentExchangeCard } from '@/components/SubagentExchangeCard';
import { InteractionCard, type RememberRequest } from '@/components/InteractionCard';
import { ArtifactCard } from '@/components/ArtifactCard';

/** 轮次跳转指令（seq 递增去重——连续点击同一轮次也能重新触发定位+高亮） */
export interface TurnJump {
  msgId: string;
  seq: number;
}

/** 错误条操作钮（对齐参照实现 Z8 复制/重试子集）：复制写「message（码 code）」
 * 打勾反馈 1.2s；重试 = resume run（空文本恢复——与审批回填恢复链同语义），
 * run 在途置灰防重复。detail 全文展开需 wire 扩展（登记不跟）。 */
function ErrorActions(props: { message: string; code: number; running?: boolean; onRetry?: () => void }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copy = () => {
    void navigator.clipboard
      ?.writeText(`${props.message}（码 ${props.code}）`)
      .then(() => {
        setCopied(true);
        if (timerRef.current) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => setCopied(false), 1200);
      });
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

/** 段展开态注册（段内容钳制批——对齐参照实现展开钮形态）：segKey→已展开。
 * 模块级 Map（虚拟化逐行重挂不丢——同 SubagentCard askDrafts 先例）；
 * setExpandedSeg 供展开行点击写回。 */
const expandedSegs = new Map<string, true>();

/** 轮次段容器包装（轮次段聚合呈现批）：段内行统一套左边框竖线 + 缩进——
 * 轻量分组感（对齐参照 section 形态，不做重卡片）。虚拟化逐行渲染下每行
 * 各画 border-l（同色同位）视觉连成一条竖线；first 行 pt、last 行 pb 收口。
 * wrap 缺席（lead 区/无头旧会话）原样透传——平铺形态零破坏。 */
function SegBox(props: { wrap?: SegWrap; children: ReactNode }) {
  if (!props.wrap) return <>{props.children}</>;
  const { first, last } = props.wrap;
  return (
    <div
      data-testid="turn-seg-row"
      data-segkey={props.wrap.segKey}
      className={`ml-3 border-l-2 border-[var(--border)] pl-3 ${first ? 'pt-0.5' : ''} ${last ? 'pb-1' : ''}`}
    >
      {props.children}
    </div>
  );
}

function Row(props: {
  item: UiItem | Extract<RenderItem, { kind: 'expand_segment' }>;
  busy?: boolean;
  running?: boolean;
  onDecision?(allow: boolean, remember?: RememberRequest): void;
  onAnswer?(answer: string, opts?: { declined?: boolean }): Promise<void>;
  onErrorRetry?: () => void;
  /** 子代理行式条目点击回调（notice 入参——ChatPage 按 runId 匹配快照开分屏）；
   *  缺省行只读不可点 */
  onOpenSubagentEntry?(notice: import('@/utils/subagentNotice').SubagentNotice): void;
  /** 段钳制展开回调（expand_segment 行点击——宿主写 expandedSegs+bump） */
  onExpandSeg?(segKey: string): void;
}) {
  const { item } = props;
  if (item.kind === 'expand_segment') {
    // 段内容钳制展开钮（对齐参照实现展开钮形态——底部中央向下箭头圆钮）：
    // 点击通知宿主展开（onExpandSeg 回调写模块级 Map + bump tick）
    return (
      <div className="relative my-1 flex h-8 items-center justify-center" data-testid="seg-expand-row">
        <div className="absolute inset-x-4 top-0 h-px bg-[var(--border)]" />
        <button
          type="button"
          data-testid="seg-expand-btn"
          aria-label={`展开段（还有 ${item.hiddenCount} 行）`}
          title={`展开段（还有 ${item.hiddenCount} 行）`}
          className="relative z-[1] flex size-7 cursor-pointer items-center justify-center rounded-full border border-[var(--border)] bg-[var(--card)] text-[var(--muted)] shadow-[var(--shadow-sm)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
          onClick={() => props.onExpandSeg?.(item.segKey)}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="m6 9 6 6 6-6" />
          </svg>
        </button>
      </div>
    );
  }
  if (item.kind === 'message')
    return (
      <MessageBubble
        item={item}
        onOpenSubagentEntry={props.onOpenSubagentEntry}
      />
    );
  if (item.kind === 'tool') return <ToolCard item={item} />;
  if (item.kind === 'artifact') return <ArtifactCard item={item} />;
  if (item.kind === 'turn_head') {
    // 轮次头（对齐参照实现 Z3 + 轮次段聚合批段头增强）：段容器开启行——状态
    // 图标（running 旋转环 / done ✓ / interrupted 停止方块 / plain 无）+
    // 状态文案（工作中/已工作 {duration}/已停止/已处理），border-b 分隔，
    // 暗淡小字弱于正文行
    const label =
      item.state === 'interrupted'
        ? '已停止'
        : item.state === 'running'
          ? '工作中'
          : item.state === 'done' && item.durationMs
            ? `已工作 ${formatWorkDuration(item.durationMs)}`
            : '已处理';
    return (
      <div
        className="flex w-full flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] pb-1.5 pt-1"
        data-testid="turn-head"
        data-state={item.state}
      >
        <span className="flex min-w-0 items-center gap-1.5 text-xs text-[var(--muted)]">
          {/* 段状态图标（motion-safe 门控动画；plain 无图标——"已处理"弱呈现） */}
          {item.state === 'running' ? (
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.5"
              strokeLinecap="round"
              className="shrink-0 text-[var(--doing)] motion-safe:animate-spin"
              aria-hidden="true"
              data-testid="turn-head-glyph"
              data-glyph="running"
            >
              <path d="M21 12a9 9 0 1 1-6.219-8.56" />
            </svg>
          ) : item.state === 'done' ? (
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.5"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="shrink-0 text-[var(--done)]"
              aria-hidden="true"
              data-testid="turn-head-glyph"
              data-glyph="done"
            >
              <path d="M20 6 9 17l-5-5" />
            </svg>
          ) : item.state === 'interrupted' ? (
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.5"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="shrink-0"
              aria-hidden="true"
              data-testid="turn-head-glyph"
              data-glyph="interrupted"
            >
              <rect x="6" y="6" width="12" height="12" rx="1.5" />
            </svg>
          ) : null}
          {label}
        </span>
      </div>
    );
  }
  if (item.kind === 'interaction') {
    // 交互生命周期卡（ask_user 提问 / shell 审批单卡全生命周期）：pending 交互态
    // 回调贯通提交链路；settled/held/unknown 摘要态纯展示
    return (
      <InteractionCard
        item={item}
        busy={props.busy}
        onDecision={props.onDecision}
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
      <span className="min-w-0 flex-1">出错了：{item.envelope.message}（码 {item.envelope.code}）</span>
      <ErrorActions
        message={item.envelope.message}
        code={item.envelope.code}
        running={props.running}
        onRetry={props.onErrorRetry}
      />
    </div>
  );
}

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

/** 进场动画壳（无 ref——react-hooks/refs 对带 ref 回调的元素整体按 ref 渲染上下文
 * 判定，动画壳内联会连坐）：动画判定首值定格（useState 初始值）——基线 effect 更新后
 * 外层重渲染不回收首载行的动画类（class 移除会中断进行中的 CSS 动画）；卸载重挂
 * （虚拟化滚动回看旧行）时新实例按当前基线判定，旧行不再重播。 */
function EnterGate(props: { animate: boolean; delay: number; children: ReactNode }) {
  const [everAnimated] = useState(props.animate);
  return (
    <div
      className={everAnimated ? 'msg-enter' : undefined}
      style={everAnimated ? { animationDelay: `${props.delay}ms` } : undefined}
    >
      {props.children}
    </div>
  );
}

export function MessageList(props: {
  items: UiItem[];
  loading?: boolean;
  loadFailed?: boolean;
  /** run 在途（首字节占位的判定源——ChatPage 装配 state.running） */
  running?: boolean;
  /** 交互提交在途（按钮统一置灰防重复提交——提交链路 busy 透传） */
  interactionBusy?: boolean;
  /** 轮次导航跳转指令（msgId 寻址 → 虚拟行 scrollToIndex 定位 + turn-flash 高亮） */
  turnJump?: TurnJump | null;
  /** 当前轮次上报（滚动跟随：轨道 active 高亮由宿主页承接） */
  onActiveTurnChange?(msgId: string | null): void;
  /** exec 决策回调（callId 寻址 approve 链路由 ChatPage 装配） */
  onInteractionDecision?(
    callId: string,
    allow: boolean,
    remember?: RememberRequest,
  ): void;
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
  /** 子代理行式条目点击回调（notice 入参——ChatPage 按 runId 匹配快照开分屏）；
   *  缺省行只读不可点 */
  onOpenSubagentEntry?(notice: import('@/utils/subagentNotice').SubagentNotice): void;
  /** 子代理实例 id → 显示名投影（轮次段聚合批：父子链胶囊名字派生的兜底源
   * ——response.name 缺席时查表；ChatPage 从快照表注入，面板不传走 response 名） */
  subagentNames?: Record<string, string>;
  /** 流尾插槽（分屏面板渲染适配批）：渲染在虚拟化消息流末尾、随流滚动——
   * 宿主页（ChatPage）挂活跃聚合胶囊与子代理来源标注条目（"挂消息流尾部"
   * 的字面落位——此前挂在页面根 flex-col 直下，数千字条目把消息区行挤塌
   * 导致分屏面板高度塌缩，真机 01a2589e 实证）。子会话面板实例不传。 */
  footer?: ReactNode;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // 贴底粘滞（升级清单 8）：仅当用户处于底部附近时新内容才自动滚到底——
  // 读历史时不劫持滚动条。jsdom 无布局（scrollHeight 恒 0）→ 距离恒 0 → 默认贴底
  const stickRef = useRef(true);
  // 贴底状态镜像（state）：滚动到底钮的显示依据（ref 变更不触发重渲染——按钮
  // 显隐必须走 state；同值 setAtBottom 被 React 收敛，滚动高频触发零额外渲染）
  const [atBottom, setAtBottom] = useState(true);
  // 段展开态写回触发器（expandedSegs Map 是模块级非响应式——点击展开行后 bump
  // 促使派生 memo 重算输出全行；Map 跨重挂存活所以展开态不因虚拟化丢）
  const [expandedTick, setExpandedTick] = useState(0);
  // 段展开写回（expand_segment 行点击——Map 登记+bump 触发派生重算输出全行）
  const onExpandSeg = useCallback((segKey: string) => {
    expandedSegs.set(segKey, true);
    setExpandedTick((v) => v + 1);
  }, []);
  // 进场动画基线（state 而非 ref：render 期读 ref.current 违反 react-hooks v7 规则）——
  // 初始装载全部行错峰淡入；此后仅追加行（index >= 基线）播动画
  //（虚拟化滚动回看旧行不重播——防反复挂载的动画噪音）
  const [enterBaseline, setEnterBaseline] = useState(0);
  // turn-flash 高亮行（row.key 寻址）：轮次跳转定位后短暂呼吸高亮即退
  const [flashRow, setFlashRow] = useState<string | null>(null);
  // active 轮次上报 rAF 合帧句柄
  const activeRafRef = useRef(0);
  // flash 计时器句柄（连跳时清理上一轮的清除定时）
  const flashTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const renderItems = useMemo(
    () =>
      deriveRenderItems(props.items, {
        subagentNames: props.subagentNames,
        expandedSegs: new Set(expandedSegs.keys()),
      }),
      // eslint-disable-next-line react-hooks/exhaustive-deps -- expandedTick 是展开态写回的重算触发器
    [props.items, props.subagentNames, expandedTick],
  );

  // 消息 id → items 数组下标（origIdx 语义）：msg-{origIdx} 锚的映射来源
  const origIdxMap = useMemo(
    () => new Map(props.items.map((it, i) => [it.id, i])),
    [props.items],
  );

  // 用户轮次在渲染流中的行（renderIndex 升序）：active 追踪与跳转定位的数据源
  const turnRows = useMemo(() => {
    const rows: { renderIndex: number; msgId: string; origIdx: number }[] = [];
    renderItems.forEach((r, i) => {
      if (r.kind !== 'single') return;
      const it = r.item;
      if (it.kind === 'message' && it.role === 'user') {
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
    estimateSize: () => 96,
    overscan: 10,
    initialRect: { width: 800, height: 600 }, // jsdom/SSR 下 scrollElement 未量测时的初始视口
  });

  const itemsEmpty = props.items.length === 0;

  // 首字节 typing 占位（审计 P2：run 开始后无文本/思考/工具活动时的等待呈现——
  // 发送后到首 delta 前页面静默的窗口补弱表面空壳气泡 + 打字光标，参照"等待中
  // 的流式占位"同形态）。流式气泡/思考旁注/工具卡活动行各自已承载运行反馈——
  // 末项为流式消息、工具卡、交互卡时不重复铺占位
  const lastItem = props.items[props.items.length - 1];
  const showTypingPlaceholder =
    !!props.running &&
    !(lastItem && (lastItem.kind === 'tool' || lastItem.kind === 'interaction')) &&
    !(lastItem && lastItem.kind === 'message' && lastItem.streaming);

  // 装载完成后的基线更新（渲染后跑，幂等 max；同值 setState 被 React 收敛不重渲染）
  useEffect(() => {
    setEnterBaseline((b) => Math.max(b, props.items.length));
  }, [props.items]);

  // 贴底自动滚：items 引用变化（rAF 合帧后的每次提交）即检查——用户读历史（非贴底）不劫持
  useEffect(() => {
    const el = parentRef.current;
    if (!el || !stickRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [props.items]);

  // 轮次跳转：msgId → 渲染行 index → scrollToIndex 顶到容器上沿 + turn-flash 1.4s
  //（JS 侧 1.5s 清 class，对齐参考实现时序）；跳转即离开贴底，粘滞关闭防拉回
  useEffect(() => {
    const jump = props.turnJump;
    if (!jump) return;
    const ri = renderItems.findIndex((r) => r.kind === 'single' && r.item.id === jump.msgId);
    if (ri < 0) return;
    const row = renderItems[ri];
    if (!row) return;
    stickRef.current = false;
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
    if (stickRef.current && turnRows.length > 0) {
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
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    stickRef.current = near;
    setAtBottom(near);
    if (!activeRafRef.current) {
      activeRafRef.current = requestAnimationFrame(() => {
        activeRafRef.current = 0;
        updateActiveTurn();
      });
    }
  };

  // 回底（滚动到底钮点击）：滚到流末 + 恢复贴底粘滞 + 钮随 atBottom 收敛隐没
  const scrollToBottom = () => {
    const el = parentRef.current;
    if (!el) return;
    stickRef.current = true;
    setAtBottom(true);
    el.scrollTop = el.scrollHeight;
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
      </div>
    );
  }

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={parentRef}
        className="flex-1 overflow-y-auto overflow-x-hidden bg-[var(--bg)] p-5"
        data-testid="message-list"
        onScroll={onScroll}
      >
      {/* 全宽消息区（无居中列，padding 20px 缩进 + 各卡片自身
          max-width 约束——交互卡/工具卡/助手气泡 88%、用户气泡 75%）；虚拟化行
          width:100% 跟随容器内容区宽，measureElement 尺寸变化自动重测 */}
      <div
        style={{ height: `${virtualizer.getTotalSize()}px`, position: 'relative', width: '100%' }}
      >
        {virtualizer.getVirtualItems().map((vi) => {
          const row = renderItems[vi.index];
          if (!row) return null;
          // 交互卡回调装配（callId 寻址键——仅交互项挂提交链路回调）
          const item = row.kind === 'single' ? row.item : null;
          const callId = item && item.kind === 'interaction' ? item.callId : null;
          const decisionCb = props.onInteractionDecision;
          const answerCb = props.onInteractionAnswer;
          // 错峰进场：delay 按序封顶 350ms（prefers-reduced-motion 由 CSS 降级）
          const animate = vi.index >= enterBaseline;
          const delay = Math.min(vi.index * 35, 350);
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
              className={row.key === flashRow ? 'turn-flash' : undefined}
              ref={virtualizer.measureElement}
              style={{
                position: 'absolute',
                top: 0,
                left: 0,
                width: '100%',
                transform: `translateY(${vi.start}px)`,
              }}
            >
              <EnterGate animate={animate} delay={delay}>
                {row.kind === 'toolGroup' ? (
                  <SegBox wrap={row.wrap}>
                    <ToolCallGroup items={row.items} />
                  </SegBox>
                ) : row.kind === 'exchange' ? (
                  // 父子交互链胶囊（轮次段聚合批）：段内同对象轮询卡序列折叠行
                  <SegBox wrap={row.wrap}>
                    <SubagentExchangeCard group={row.group} />
                  </SegBox>
                ) : (
                  <SegBox wrap={row.wrap}>
                    <Row
                      item={row.kind === 'expand_segment' ? row : (row.item as UiItem)}
                      busy={props.interactionBusy}
                      running={props.running}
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
                      onOpenSubagentEntry={props.onOpenSubagentEntry}
                      onExpandSeg={onExpandSeg}
                    />
                  </SegBox>
                )}
              </EnterGate>
            </div>
          );
        })}
      </div>
      {/* 首字节占位行（虚拟化容器外——单行固定不进流；弱表面空壳 + typing 光标） */}
      {showTypingPlaceholder ? (
        <div className="flex justify-start py-2" data-testid="typing-placeholder">
          <div className="w-fit max-w-[88%] rounded-[var(--radius)] border border-[var(--assistant-border)] bg-[var(--assistant-bg)] px-[18px] py-[14px] text-sm [border-bottom-left-radius:4px] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <span className="typing" />
          </div>
        </div>
      ) : null}
      {/* 流尾插槽（宿主页子代理区挂载点）：虚拟化流末尾随流滚动——贴底自动滚
          （scrollTop=scrollHeight）天然覆盖插槽高度 */}
      {props.footer ? (
        <div data-testid="message-list-footer">{props.footer}</div>
      ) : null}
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
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M12 5v14" />
            <path d="m19 12-7 7-7-7" />
          </svg>
        </button>
      ) : null}
    </div>
  );
}
