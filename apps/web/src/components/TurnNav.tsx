import { useEffect, useRef, useState } from 'react';

/** 轮次条目（用户提问轮）：idx=items 数组下标（msg-{origIdx} 锚语义）、
 * msgId=虚拟行寻址键（消息 id 稳定）、preview=问题预览文本、time=发送时刻
 * ISO 8601（可选——title 时间段数据源，审计 P3 #22；缺席时 title 省略时间段）。 */
export interface TurnEntry {
  idx: number;
  msgId: string;
  preview: string;
  time?: string;
}

/** 发送时刻 → HH:MM（对齐参考实现 formatTurnTime；无效时刻返回空串省略时间段）。 */
function formatTurnTime(ts: string | undefined): string {
  if (!ts) return '';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return '';
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function ArrowUpIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 4h18" />
      <path d="m9 14 3-3 3 3" />
      <path d="M12 11v9" />
    </svg>
  );
}

function ArrowDownIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 20h18" />
      <path d="m9 10 3 3 3-3" />
      <path d="M12 13V4" />
    </svg>
  );
}

/**
 * 会话内用户轮次导航（minimap 式短横线轨道，形态对齐参考实现 turn-sidebar）：
 * 一条短横线=一轮提问、当前轮高亮；顶/底箭头跳转首末轮；悬停轨道展开全部
 * 轮次问题预览浮层（当前轮蓝色高亮 + 右侧短横线标记，点击跳转）。
 * 跳转本身由宿主页执行（虚拟化 scrollToIndex 定位 + turn-flash 高亮），
 * 本组件只负责轨道呈现与 active 跟随滚动。
 */
export function TurnNav(props: {
  turns: TurnEntry[];
  activeMsgId: string | null;
  onJump(msgId: string): void;
}) {
  const { turns, activeMsgId, onJump } = props;
  // 轨道悬停浮层：展开时把当前轮滚到浮层中部（对齐参考实现）
  const [hover, setHover] = useState(false);
  const listRef = useRef<HTMLDivElement>(null);
  const flyoutRef = useRef<HTMLDivElement>(null);
  const activeIdx = turns.find((t) => t.msgId === activeMsgId)?.idx ?? null;

  // 悬停展开瞬间：浮层内当前轮滚到中部
  useEffect(() => {
    if (!hover || activeIdx == null) return;
    flyoutRef.current
      ?.querySelector(`[data-flyout-idx="${activeIdx}"]`)
      ?.scrollIntoView({ block: 'center' });
  }, [hover, activeIdx]);

  // active 变化时，把对应轮次项滚到轨道中部，避免当前项被挤出可视区；
  // 只滚侧栏轨道、不影响主消息区（scrollTop 手动定位，对齐参考实现）
  useEffect(() => {
    const list = listRef.current;
    if (!list || activeIdx == null) return;
    const el = list.querySelector(`[data-turn-idx="${activeIdx}"]`);
    if (!(el instanceof HTMLElement)) return;
    try {
      const target = el.offsetTop - list.clientHeight / 2 + el.offsetHeight / 2;
      list.scrollTo({ top: Math.max(0, target), behavior: 'smooth' });
    } catch {
      // jsdom 等无布局环境无滚动语义：跳过（真浏览器侧生效）
    }
  }, [activeIdx]);

  if (turns.length === 0) return null;

  return (
    <aside
      className="turn-nav"
      data-testid="turn-nav"
      onMouseEnter={() => setHover(true)}
      onMouseLeave={() => setHover(false)}
    >
      <button
        type="button"
        className="rail-btn"
        title="跳转至会话开头"
        onClick={() => {
          const first = turns[0];
          if (first) onJump(first.msgId);
        }}
      >
        <ArrowUpIcon />
      </button>
      <div className="turn-list" ref={listRef}>
        {turns.map((t, i) => {
          // title 时间段（审计 P3 #22 对齐参考实现「#N · HH:MM · 预览」形态；
          // timestamp 缺席/无效时回落纯序号+预览）
          const time = formatTurnTime(t.time);
          return (
            <button
              key={t.msgId}
              type="button"
              data-turn-idx={t.idx}
              className={`rail-dash${t.msgId === activeMsgId ? ' active' : ''}`}
              title={`#${i + 1}${time ? ` · ${time}` : ''} · ${t.preview}`}
              onClick={() => onJump(t.msgId)}
            />
          );
        })}
      </div>
      <button
        type="button"
        className="rail-btn"
        title="跳转至会话结尾"
        onClick={() => {
          const last = turns[turns.length - 1];
          if (last) onJump(last.msgId);
        }}
      >
        <ArrowDownIcon />
      </button>

      {/* 悬停浮层：全部轮次问题预览（当前轮蓝色高亮 + 右侧短横线标记） */}
      {hover ? (
        <div className="rail-flyout" data-testid="turn-flyout">
          <div className="rail-flyout-scroll" ref={flyoutRef}>
            {turns.map((t) => (
              <div
                key={t.msgId}
                data-flyout-idx={t.idx}
                className={`rail-flyout-item${t.msgId === activeMsgId ? ' active' : ''}`}
                onClick={() => onJump(t.msgId)}
              >
                <span className="flyout-text">{t.preview}</span>
                <span className={`flyout-dash${t.msgId === activeMsgId ? ' active' : ''}`} />
              </div>
            ))}
          </div>
        </div>
      ) : null}
    </aside>
  );
}
