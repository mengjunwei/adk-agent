// 父子交互链胶囊（轮次段聚合呈现批——段内特化折叠）：段内同子代理对象的
// message_subagent/subagent_status 轮询卡序列折叠为一行（"与子代理 {name}
// 交互 · N 次"），点击展开逐卡 ToolCard——重复轮询卡不再逐张平铺。
// 形态对齐 ToolCallGroup（安静文本行 + chevron + 展开竖轨缩进；无卡片盒）。
import { useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import { ToolCard } from '@/components/ToolCard';
import type { ExchangeGroup } from '@/utils/turnSegments';

/** 链胶囊展开态记忆（模块级 Set——ToolCallGroup expandedGroups 先例同款）：
 * 虚拟化卸载重挂后 useState 归零，展开态按链键记忆（键=链首卡 id——链锚稳定
 * 则键稳定）。 */
const expandedExchanges = new Set<string>();

/** 清空链胶囊展开态记忆（ChatPage 会话切换 cleanup 调用——测试隔离同用）。 */
export function resetExchangeExpandMemo(): void {
  expandedExchanges.clear();
}

export function SubagentExchangeCard(props: { group: ExchangeGroup }) {
  const { group } = props;
  const chainKey = group.cards[0]?.id ?? '';
  const [open, setOpen] = useState(() => expandedExchanges.has(chainKey));
  const toggleOpen = () => {
    setOpen((v) => {
      if (v) expandedExchanges.delete(chainKey);
      else expandedExchanges.add(chainKey);
      return !v;
    });
  };
  // 胶囊文案：名字可得「与子代理 {name} 交互 · N 次」；未知回落「与子代理交互 · N 次」
  const label = group.name
    ? `与子代理 ${group.name} 交互 · ${group.cards.length} 次`
    : `与子代理交互 · ${group.cards.length} 次`;
  return (
    <div className="my-1.5 max-w-[88%]" data-testid="subagent-exchange" data-open={open ? 'true' : undefined}>
      <button
        type="button"
        className="group-head -ml-2 inline-flex max-w-full cursor-pointer items-center gap-2 rounded-[var(--radius-sm)] px-2 py-[3px] text-xs text-[var(--muted)] transition-colors duration-150 hover:bg-[var(--tool-head-hover)] hover:text-[var(--text-h)]"
        aria-expanded={open}
        data-testid="subagent-exchange-head"
        onClick={() => toggleOpen()}
      >
        {/* 链胶囊标识位：消息收发图标（message_subagent/subagent_status 族的
            轮询链语义——气泡+箭头）；运行中链挂渐变流动文字 */}
        <svg
          width="13"
          height="13"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
          className={`shrink-0 ${group.running ? 'text-[var(--doing)]' : ''}`}
          aria-hidden="true"
        >
          <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          <path d="M10 7h6" />
        </svg>
        <span
          className={`min-w-0 truncate font-medium ${group.running ? 'gradient-text' : ''}`}
          title={label}
        >
          {label}
        </span>
        {/* 运行中链小点（收起态的活动指示——与子代理轮询在途语义） */}
        {group.running ? (
          <span
            className="inline-block h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-[var(--doing)]"
            data-testid="subagent-exchange-live"
            aria-hidden="true"
          />
        ) : null}
        <span className={`chevron-quiet text-[10px] ${open ? 'expanded rotate-90' : ''}`}>▸</span>
      </button>
      {open ? (
        <div
          className="mx-0 my-1.5 ml-2 flex flex-col gap-2 border-l border-[var(--border)] pl-3.5"
          data-testid="subagent-exchange-body"
        >
          {group.cards.map((it, i) => (
            <ToolCard key={`${it.id}-${i}`} item={it as ToolCallItem} inGroup />
          ))}
        </div>
      ) : null}
    </div>
  );
}
