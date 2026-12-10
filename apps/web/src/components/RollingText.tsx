import { useEffect, useRef, useState, type ReactNode } from 'react';

// 竖向滚动切换文字（对齐参照实现 ST / i2e）：内容键变化时，新内容自下方 0.8em
// 浮入、旧内容向上 0.8em 浮出——时间线"推进感"的唯一文字动效。没有定时轮播，
// 全部由内容变化触发；内容键不变（仅刷新版本变）时原地更新不动画。
// 节拍常量与参照实现同源：每条最短停留 800ms（X0e）、过渡 300ms（$0e，
// cubic-bezier(.4,0,.2,1)）、队列上限 2（Q0e）、停留期超时 250ms 以上只留最新
// 一条（Z0e——高频更新不逐条补播，直接推进到最新）。
// enabled=false / prefers-reduced-motion → 纯静态渲染（参照 n2e 判定）。
const HOLD_MS = 800;
const LATE_MS = 250;
const QUEUE_MAX = 2;

interface Entry {
  key: string;
  node: ReactNode;
  /** 是否播放入场动画（首条内容不播——参照 AnimatePresence initial:false） */
  enter: boolean;
}

/** 入队（参照 i2e 的 s）：同键条目原地替换；队空直接入队；否则保留队首 + 本条。 */
function enqueue(queue: readonly Entry[], e: Entry): Entry[] {
  const i = queue.findIndex((x) => x.key === e.key);
  if (i >= 0) {
    const copy = queue.slice();
    copy[i] = e;
    return copy;
  }
  if (queue.length === 0) return [e];
  return [queue[0] as Entry, e].slice(0, QUEUE_MAX);
}

/** 取下一条（参照 t2e）：停留期已超时 LATE_MS 且队列多于一条 → 只留最新一条。 */
function splitNext(queue: readonly Entry[], lateMs: number): { next?: Entry; rest: Entry[] } {
  if (lateMs > LATE_MS && queue.length > 1) {
    const last = queue[queue.length - 1];
    return last ? { next: last, rest: [] } : { rest: [] };
  }
  const [next, ...rest] = queue;
  return { next, rest };
}

/** 展示节拍控制器（ref 逻辑态 + setState——effect 与定时器回调内读写） */
interface Ticker {
  shownRef: { current: Entry };
  queue: { current: Entry[] };
  animating: { current: boolean };
  plannedEnd: { current: number };
  holdTimer: { current: number | null };
  animate: { current: boolean };
  setShown: (e: Entry) => void;
  setLeaving: (e: Entry | null) => void;
}

/** 展示一条：当前条目转为退出位（动画开启时），起最短停留计时，到点取下一条。 */
function show(t: Ticker, e: Entry): void {
  const prev = t.shownRef.current;
  t.shownRef.current = e;
  t.setShown(e);
  t.setLeaving(prev.key !== e.key && t.animate.current ? prev : null);
  if (t.holdTimer.current !== null) window.clearTimeout(t.holdTimer.current);
  if (!t.animate.current) {
    t.animating.current = false;
    t.queue.current = [];
    t.holdTimer.current = null;
    return;
  }
  t.animating.current = true;
  t.plannedEnd.current = performance.now() + HOLD_MS;
  t.holdTimer.current = window.setTimeout(() => {
    t.holdTimer.current = null;
    t.animating.current = false;
    // 过渡时长 300ms 远短于停留期——退出位此时已播完，收账
    t.setLeaving(null);
    const { next, rest } = splitNext(t.queue.current, performance.now() - t.plannedEnd.current);
    t.queue.current = rest;
    if (next) show(t, next);
  }, HOLD_MS);
}

/** 系统减弱动效偏好（参照 r2e）——动态跟随媒体查询变化。 */
export function useReducedMotion(): boolean {
  const [reduced, setReduced] = useState(
    () =>
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches,
  );
  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)');
    const onChange = () => setReduced(mq.matches);
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, []);
  return reduced;
}

export function RollingText(props: {
  /** 内容键：变化才滚动切换 */
  contentKey: string;
  /** 同键内容的刷新版本（流式增量文本）——只原地更新，不触发滚动 */
  contentRefreshVersion?: unknown;
  children: ReactNode;
  /** 尾随静态内容（不参与滚动——参照 trailingText） */
  trailing?: ReactNode;
  /** 动画开关（缺省开；false = 纯静态渲染） */
  enabled?: boolean;
  /** 自身裁剪滚动溢出（缺省开；嵌入方自带滚动/裁剪盒时关——如思考行 ticker） */
  clip?: boolean;
}) {
  const reduced = useReducedMotion();
  const animate = props.enabled !== false && !reduced;
  const [shown, setShown] = useState<Entry>(() => ({
    key: props.contentKey,
    node: props.children,
    enter: false,
  }));
  const [leaving, setLeaving] = useState<Entry | null>(null);
  // 逻辑态走 ref（effect / 定时器回调内读写——渲染只读 state）
  const shownRef = useRef(shown);
  const lastRendered = useRef(shown);
  const queue = useRef<Entry[]>([]);
  const animating = useRef(false);
  const plannedEnd = useRef(0);
  const holdTimer = useRef<number | null>(null);
  const animateRef = useRef(animate);

  useEffect(() => {
    animateRef.current = animate;
  });

  // 内容到达（内容键 / children / 动画开关变化后判定——参照 i2e 的逐提交 effect；
  // children 是每次父渲染的新 JSX 对象，实际等价逐提交）
  useEffect(() => {
    const entry: Entry = {
      key: props.contentKey,
      node: props.children,
      enter: animateRef.current,
    };
    const sameAsLast = lastRendered.current.key === entry.key;
    lastRendered.current = entry;
    // 静态模式：渲染直接取 children，逻辑态不动（恢复动画时经下方分支补齐）
    if (!animate) return;
    // 同键：原地更新（渲染期直接取最新 children）
    if (sameAsLast && shownRef.current.key === entry.key) return;
    const ticker: Ticker = {
      shownRef,
      queue,
      animating,
      plannedEnd,
      holdTimer,
      animate: animateRef,
      setShown,
      setLeaving,
    };
    if (animating.current || queue.current.length > 0) {
      queue.current = enqueue(queue.current, entry);
      return;
    }
    show(ticker, entry);
  }, [props.contentKey, props.children, animate]);

  // 卸载清计时器
  useEffect(
    () => () => {
      if (holdTimer.current !== null) window.clearTimeout(holdTimer.current);
    },
    [],
  );

  if (!animate)
    return (
      <>
        {props.children}
        {props.trailing}
      </>
    );
  // 同键期间取最新 children（流式增量原地更新）；异键（排队中）取入队时快照
  const node = shown.key === props.contentKey ? props.children : shown.node;
  const leavingNode = leaving?.key === props.contentKey ? props.children : leaving?.node;
  return (
    <span
      className={`relative inline-flex min-w-0 items-center gap-2 whitespace-nowrap align-middle${
        props.clip === false ? '' : ' overflow-hidden'
      }`}
      data-testid="rolling-text"
      data-rolling={leaving ? 'true' : undefined}
    >
      {leaving ? (
        <span
          key={`out:${leaving.key}`}
          aria-hidden="true"
          className="roll-out absolute inset-0 inline-flex min-w-0 items-center gap-2"
        >
          {leavingNode}
        </span>
      ) : null}
      <span
        key={`in:${shown.key}`}
        className={`inline-flex min-w-0 items-center gap-2${shown.enter ? ' roll-in' : ''}`}
      >
        {node}
      </span>
      {props.trailing}
    </span>
  );
}
