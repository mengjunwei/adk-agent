import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { UiItem } from '@/state/chat';
import { deriveRenderItems } from '@/utils/chatFlow';
import { MessageBubble } from '@/components/MessageBubble';
import { ToolCard } from '@/components/ToolCard';
import { ToolCallGroup } from '@/components/ToolCallGroup';
import { InteractionCard } from '@/components/InteractionCard';

function Row(props: {
  item: UiItem;
  busy?: boolean;
  onDecision?(allow: boolean, remember: boolean): void;
  onAnswer?(answer: string, opts?: { declined?: boolean }): Promise<void>;
}) {
  const { item } = props;
  if (item.kind === 'message') return <MessageBubble item={item} />;
  if (item.kind === 'tool') return <ToolCard item={item} />;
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
    <div className="my-1.5 rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
      出错了：{item.envelope.message}（码 {item.envelope.code}）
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
  /** 交互提交在途（按钮统一置灰防重复提交——提交链路 busy 透传） */
  interactionBusy?: boolean;
  /** exec 决策回调（callId 寻址 approve 链路由 ChatPage 装配） */
  onInteractionDecision?(callId: string, allow: boolean, remember: boolean): void;
  /** ask 回答回调（callId 寻址 ask-answer 链路由 ChatPage 装配）；opts.declined=
   *  拒绝回答方向（固定文案通道，denied 落定灰显） */
  onInteractionAnswer?(
    callId: string,
    answer: string,
    opts?: { declined?: boolean },
  ): Promise<void>;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  // 贴底粘滞（升级清单 8）：仅当用户处于底部附近时新内容才自动滚到底——
  // 读历史时不劫持滚动条。jsdom 无布局（scrollHeight 恒 0）→ 距离恒 0 → 默认贴底
  const stickRef = useRef(true);
  // 进场动画基线（state 而非 ref：render 期读 ref.current 违反 react-hooks v7 规则）——
  // 初始装载全部行错峰淡入；此后仅追加行（index >= 基线）播动画
  //（虚拟化滚动回看旧行不重播——防反复挂载的动画噪音）
  const [enterBaseline, setEnterBaseline] = useState(0);

  const renderItems = useMemo(() => deriveRenderItems(props.items), [props.items]);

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

  const onScroll = () => {
    const el = parentRef.current;
    if (!el) return;
    stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };

  // 装载请求期：骨架屏（items 空白是请求中而非空会话）
  if (props.loading) {
    return (
      <div className="flex-1 overflow-y-auto bg-[var(--bg)] p-5" data-testid="message-list">
        <div className="mx-auto w-full max-w-3xl">
          <ListSkeleton />
        </div>
      </div>
    );
  }
  // 装载失败且无可渲染内容：错误横幅（对齐 run_error 横幅样式）
  if (props.loadFailed && itemsEmpty) {
    return (
      <div className="flex-1 overflow-y-auto bg-[var(--bg)] p-5" data-testid="message-list">
        <div className="mx-auto w-full max-w-3xl">
          <div className="my-2 rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
            会话历史装载失败，请稍后重试
          </div>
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
    <div
      ref={parentRef}
      className="flex-1 overflow-y-auto bg-[var(--bg)] p-5"
      data-testid="message-list"
      onScroll={onScroll}
    >
      {/* 居中列（对齐 cortex 骨架比例）：消息与 composer 同列宽——max-w-3xl
          （768px，同源参考实现 scheduled-banner 的 760px 列语言），虚拟化行
          width:100% 跟随列宽，无需改动量测逻辑 */}
      <div className="mx-auto w-full max-w-3xl">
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
          return (
            <div
              key={row.key}
              data-index={vi.index}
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
                  <ToolCallGroup items={row.items} />
                ) : (
                  <Row
                    item={item as UiItem}
                    busy={props.interactionBusy}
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
                  />
                )}
              </EnterGate>
            </div>
          );
        })}
        </div>
      </div>
    </div>
  );
}
