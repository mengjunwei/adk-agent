import { useEffect, useRef, useState } from 'react';

/** 轮次条目（用户提问轮）：idx=items 数组下标（msg-{origIdx} 锚语义）、
 * msgId=虚拟行寻址键（消息 id 稳定）、preview=问题预览文本、answer=该轮助手
 * 回答预览（悬停浮卡副文）、time=发送时刻 ISO 8601（可选——浮卡时间段数据源）、
 * running=该轮在途。 */
export interface TurnEntry {
  idx: number;
  msgId: string;
  preview: string;
  answer?: string;
  time?: string;
  running?: boolean;
}

/** 发送时刻 → HH:MM（对齐参考实现 formatTurnTime；无效时刻返回空串省略时间段）。 */
function formatTurnTime(ts: string | undefined): string {
  if (!ts) return '';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return '';
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** 刻度视觉态（参照 ryt：按与悬停项的距离取峰 / 近 / 中 / 静息）。 */
type Tone = 'idle' | 'active' | 'peak' | 'near' | 'mid';

function toneOf(index: number, active: boolean, hover: number | null): Tone {
  if (hover === null) return active ? 'active' : 'idle';
  const d = Math.abs(index - hover);
  return d === 0 ? 'peak' : d === 1 ? 'near' : d === 2 ? 'mid' : 'idle';
}

/**
 * 轮次导航（对齐参照实现 jAn/MAn：会话列左缘的极简刻度条）：
 * 一枚 8×2px 刻度 = 一轮提问（纵向 10px 一格），激活轮实色、其余弱色；悬停
 * 某枚刻度时相邻刻度按距离放大提亮（峰 / 近 / 中），右侧浮出该轮预览卡
 * （问题 + 回答预览 + 序号时刻）；点击跳转。没有轨道容器与上下箭头。
 * 跳转本身由宿主页执行（虚拟化 scrollToIndex 定位 + turn-flash 高亮），
 * 本组件只负责刻度呈现与 active 跟随滚动。不足两轮不出刻度（参照
 * `p.length<2` 不渲染——占位宽度保留，消息列与输入框对齐不变）。
 */
export function TurnNav(props: {
  turns: TurnEntry[];
  activeMsgId: string | null;
  onJump(msgId: string): void;
}) {
  const { turns, activeMsgId, onJump } = props;
  // 悬停的刻度下标（相邻刻度的视觉态源）；浮卡贴该刻度右侧
  const [hover, setHover] = useState<number | null>(null);
  const [cardTop, setCardTop] = useState(0);
  const navRef = useRef<HTMLElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const dashRefs = useRef<(HTMLElement | null)[]>([]);
  const hoverRef = useRef<number | null>(null);

  // 浮卡纵向定位：刻度中心在导航内的纵向位置（刻度列在导航里竖向居中——加上
  // 列自身偏移，再减滚动偏移；刻度列会裁切浮卡，浮卡挂在列外按刻度定位）。
  // 超出导航上下沿时收进导航内（长会话首 / 末刻度）
  useEffect(() => {
    const nav = navRef.current;
    const list = listRef.current;
    if (!nav || !list) return;
    const place = () => {
      const idx = hoverRef.current;
      const el = idx === null ? undefined : dashRefs.current[idx];
      if (!el) return;
      const center = list.offsetTop + el.offsetTop - list.scrollTop + el.offsetHeight / 2;
      const half = (cardRef.current?.offsetHeight ?? 0) / 2;
      const low = 8 + half;
      const high = nav.clientHeight - 8 - half;
      setCardTop(half > 0 && high > low ? Math.min(Math.max(center, low), high) : center);
    };
    place();
    list.addEventListener('scroll', place);
    return () => list.removeEventListener('scroll', place);
  }, [hover]);

  // active 变化时，把对应轮次刻度滚到列中部，避免当前项被挤出可视区；
  // 只滚刻度列、不影响主消息区（scrollTop 手动定位，对齐参考实现）
  const activeIdx = turns.findIndex((t) => t.msgId === activeMsgId);
  useEffect(() => {
    const list = listRef.current;
    if (!list || activeIdx < 0) return;
    const el = dashRefs.current[activeIdx];
    if (!(el instanceof HTMLElement)) return;
    try {
      const target = el.offsetTop - list.clientHeight / 2 + el.offsetHeight / 2;
      list.scrollTo({ top: Math.max(0, target), behavior: 'smooth' });
    } catch {
      // jsdom 等无布局环境无滚动语义：跳过（真浏览器侧生效）
    }
    // 依赖只取 activeIdx：turns 引用变化（流式增量）不重滚
  }, [activeIdx]);

  if (turns.length === 0) return null;
  const hovered = hover === null ? undefined : turns[hover];
  const hoveredTime = hovered ? formatTurnTime(hovered.time) : '';

  return (
    <aside
      className="turn-nav"
      data-testid="turn-nav"
      ref={navRef}
      onPointerLeave={() => {
        hoverRef.current = null;
        setHover(null);
      }}
    >
      {turns.length >= 2 ? (
        <div className="turn-list" ref={listRef}>
          {turns.map((t, i) => {
            // 浮卡时间段（审计 P3 #22 对齐参考实现「#N · HH:MM · 预览」形态；
            // timestamp 缺席/无效时只出序号）
            const active = t.msgId === activeMsgId;
            const time = formatTurnTime(t.time);
            return (
              <button
                key={t.msgId}
                type="button"
                data-turn-idx={t.idx}
                data-tone={toneOf(i, active, hover)}
                data-active={active ? 'true' : 'false'}
                data-running={t.running ? 'true' : 'false'}
                aria-current={active ? 'location' : undefined}
                aria-label={`跳转到第 ${i + 1} 个问题`}
                title={`#${i + 1}${time ? ` · ${time}` : ''} · ${t.preview}`}
                ref={(el) => {
                  dashRefs.current[i] = el;
                }}
                className="rail-dash"
                onClick={() => onJump(t.msgId)}
                onPointerEnter={() => {
                  hoverRef.current = i;
                  setHover(i);
                }}
                onFocus={() => {
                  hoverRef.current = i;
                  setHover(i);
                }}
                onBlur={() => {
                  hoverRef.current = null;
                  setHover(null);
                }}
              >
                <span className="rail-dash-enter" aria-hidden="true">
                  <span className="rail-dash-bar" />
                </span>
              </button>
            );
          })}
        </div>
      ) : null}
      {/* 悬停浮卡：该轮问题 + 回答预览（贴刻度右侧，对齐参考实现单枚刻度的预览卡） */}
      {hovered ? (
        <div
          className="rail-card"
          role="tooltip"
          data-testid="turn-card"
          ref={cardRef}
          style={{ top: `${cardTop}px` }}
        >
          <p className="rail-card-q">{hovered.preview}</p>
          {hovered.answer ? <p className="rail-card-a">{hovered.answer}</p> : null}
          <p className="rail-card-meta">
            #{(hover ?? 0) + 1}
            {hoveredTime ? ` · ${hoveredTime}` : ''}
            {hovered.running ? ' · 工作中' : ''}
          </p>
        </div>
      ) : null}
    </aside>
  );
}
