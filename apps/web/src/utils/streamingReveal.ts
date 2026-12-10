/**
 * 流式正文逐词浮现（对齐参照实现 gXt 一组：streamingRevealRehypePlugin）。
 *
 * 流式期 Markdown 每次增量都重解析。本插件挂在 rehype 链末尾（sanitize / harden
 * 之后），把正文文本切成「单元」——西文按词（Intl.Segmenter 词粒度，无
 * Segmenter 时回落正则）、中日文按单字——每个非空白单元包一层 span；本次新到
 * 的单元带 data-zcode-reveal="new" 与逐单元延迟（--zcode-reveal-delay），配合
 * index.css 的 @starting-style 透明起步 → 300ms ease-out 淡入：新词依次浮现，
 * 旧词原地不动（settled）。纯空白单元保持裸文本节点，不占延迟位。
 *
 * 「新」的判定：每块（Streamdown 分块）渲染出的纯文本在提交后进已提交快照
 * （最近 16 条）。下次渲染时该块文本若延续某条快照（快照是它的前缀，至多只差
 * 几个收尾语法字符，且新增不超过增量上限），快照长度之内即已浮现，之后的
 * 单元才算新；对不上任何快照（改写 / 新块）则整块按新处理。
 *
 * 延迟排布不是固定值，按到达速率自适应：两次提交间隔 ≤300ms 时，用其间新
 * 单元数 / 耗时更新速率与提交间隔的指数滑动平均；一批新单元在 80~250ms 的
 * 引导窗内匀开（每单元间隔上限 40ms），且不早于上一批的结束时刻。同一块
 * 文本再次渲染（未提交）沿用原排程，不重排延迟。
 *
 * 不切分的区域：代码块 / SVG / 公式（pre / svg / math）内部整段跳过（只计
 * 文本长度）；行内码整体作为一个单元；列表项的项目符号（::marker）同步淡入。
 */
/** hast 节点的结构子集（免引 @types/hast——插件只读写 tagName / properties / children / value）。 */
export interface RevealNode {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: RevealNode[];
}

/** rehype 插件（attacher 形态：返回 transformer；与 Streamdown 的插件链签名结构兼容）。 */
export type StreamingRevealPlugin = () => (tree: RevealNode) => void;

/** 一块文本的一批浮现排程（now 取样时刻 / start 首单元时刻 / interval 单元间隔 / end 末单元时刻）。 */
interface RevealSchedule {
  now: number;
  start: number;
  interval: number;
  end: number;
  count: number;
}

interface RevealState {
  /** 已提交的块文本快照（最近 COMMITTED_HISTORY 条） */
  committed: string[];
  /** 本次渲染各块产出的文本，提交时并入 committed */
  pending: string[];
  /** 已提交排程的最晚结束时刻（其后新批次不早于它起步） */
  clock: number;
  /** 到达速率（单元 / 毫秒）的指数滑动平均 */
  rate?: number;
  /** 提交间隔（毫秒）的指数滑动平均 */
  gap?: number;
  /** 上次提交时最近一批排程的取样时刻 */
  arrival: number;
  /** 已排程未提交的块文本 → 排程 */
  pendingSchedules: Map<string, RevealSchedule>;
}

/** 内部整段跳过的标签（代码块 / SVG / math 元素）。 */
const SKIP_TAGS = new Set(['pre', 'svg', 'math']);

/** 公式容器整段跳过：remark-math 产出 math/math-inline/math-display 类元素，
 *  KaTeX 挂载后是 katex 族类——逐词浮现不切公式内部（原子渲染）。 */
function hasMathClass(node: RevealNode): boolean {
  const className = node.properties?.className;
  return (
    Array.isArray(className) &&
    className.some(
      (c) =>
        typeof c === 'string' &&
        (c === 'math' || c.startsWith('math-') || c === 'katex' || c.startsWith('katex-')),
    )
  );
}
/** 单元间隔上限（BYt=40） */
const MAX_INTERVAL_MS = 40;
/** 引导窗上限：一批新单元的延迟跨度不超过它（VYt=250） */
const WINDOW_MS = 250;
/** 引导窗下限：即便速率很快也铺满至少这么长（HYt=80） */
const LEAD_MIN_MS = 80;
/** 引导时长按「至少这么多个单元的到达时间」估（UYt=6） */
const RATE_UNITS = 6;
/** 引导时长不短于提交间隔的这么多倍（WYt=1.5） */
const GAP_FACTOR = 1.5;
/** 首单元延迟下限（GYt=15） */
const OFFSET_MIN_MS = 15;
/** 提交间隔超过它就不计入速率估计（KYt=300） */
const RATE_WINDOW_MS = 300;
/** 速率 / 间隔滑动平均的系数（qYt=.3） */
const RATE_SMOOTHING = 0.3;
/** 速率估计的最小耗时（JYt=10） */
const RATE_MIN_ELAPSED_MS = 10;
/** 速率未知时：一批新单元铺开的总时长（YYt=30） */
const DEFAULT_LEAD_MS = 30;
/** 增量流式上限：单块一次新增超过它就不算延续，整块按新浮现（XYt=600） */
const INCREMENTAL_MAX_APPEND = 600;
/** 已提交快照的保留条数（ZYt=16） */
const COMMITTED_HISTORY = 16;
/** 快照前缀之后允许残留的收尾语法长度上限（QYt=8） */
const CLOSING_SYNTAX_MAX = 8;

/** 无 Intl.Segmenter 时的切分：空白 / 字母数字下划线连排 / 其它单字符。 */
const WORD_FALLBACK = /\s+|[\p{L}\p{N}_]+|[^\s\p{L}\p{N}_]/gu;
/** 中日文：词粒度切不细，按单字浮现。 */
const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;
const ALNUM = /[\p{L}\p{N}]/u;

let segmenter: Intl.Segmenter | null | undefined;

function wordSegmenter(): Intl.Segmenter | null {
  if (segmenter === undefined) {
    segmenter =
      typeof Intl !== 'undefined' && typeof Intl.Segmenter === 'function'
        ? new Intl.Segmenter(undefined, { granularity: 'word' })
        : null;
  }
  return segmenter;
}

/** 文本 → 浮现单元（西文按词、空白单独成元、中日文按字）。 */
export function revealUnits(text: string): string[] {
  const seg = wordSegmenter();
  const tokens = seg
    ? Array.from(seg.segment(text), (part) => part.segment)
    : (text.match(WORD_FALLBACK) ?? [text]);
  const units: string[] = [];
  for (const token of tokens) {
    if (CJK.test(token)) units.push(...Array.from(token));
    else units.push(token);
  }
  return units;
}

function clamp(value: number, low: number, high: number): number {
  return Math.min(high, Math.max(low, value));
}

function commonPrefixLength(a: string, b: string): number {
  const max = Math.min(a.length, b.length);
  let i = 0;
  while (i < max && a.charCodeAt(i) === b.charCodeAt(i)) i += 1;
  return i;
}

/** 快照相对当前文本的已浮现长度：快照须是当前文本的前缀（至多残留几个收尾
 *  语法字符）；对不上返回 0。 */
function committedPrefixLength(text: string, snapshot: string): number {
  const prefix = commonPrefixLength(text, snapshot);
  if (prefix === 0) return 0;
  const remainder = snapshot.slice(prefix);
  if (remainder.length > CLOSING_SYNTAX_MAX || ALNUM.test(remainder)) return 0;
  return prefix;
}

/** 当前文本的已浮现偏移：延续自某条快照（且一次新增不超过增量上限——参照
 *  aXt 的 600 字符判定，这里按块文本计）时取最长那条的长度，否则 0。 */
function committedOffset(text: string, snapshots: string[]): number {
  let offset = 0;
  for (const snapshot of snapshots) {
    if (text.length - snapshot.length > INCREMENTAL_MAX_APPEND) continue;
    offset = Math.max(offset, committedPrefixLength(text, snapshot));
  }
  return offset;
}

/** 提交（渲染落定后调用）：结算排程 → 更新到达速率；本次渲染的块文本并入
 *  已提交快照（被新文本延续的旧快照让位）。 */
function commitReveal(state: RevealState): void {
  if (state.pendingSchedules.size > 0) {
    let count = 0;
    let now = -Infinity;
    for (const schedule of state.pendingSchedules.values()) {
      state.clock = Math.max(state.clock, schedule.end);
      count += schedule.count;
      now = Math.max(now, schedule.now);
    }
    state.pendingSchedules.clear();
    const elapsed = now - state.arrival;
    // 提交跟得够紧才计入速率（停顿后的突发不算「到达快」）
    if (elapsed <= RATE_WINDOW_MS) {
      const rate = count / Math.max(elapsed, RATE_MIN_ELAPSED_MS);
      state.rate =
        state.rate === undefined ? rate : state.rate + (rate - state.rate) * RATE_SMOOTHING;
      state.gap =
        state.gap === undefined ? elapsed : state.gap + (elapsed - state.gap) * RATE_SMOOTHING;
    }
    state.arrival = now;
  }
  if (state.pending.length === 0) return;
  let committed = [...state.committed];
  for (const text of state.pending) {
    if (text.length === 0) continue;
    committed = committed.filter((snapshot) => committedPrefixLength(text, snapshot) === 0);
    committed.push(text);
  }
  state.committed = committed.slice(-COMMITTED_HISTORY);
  state.pending = [];
}

/** 一批新单元的排程：同一块文本未提交时沿用；延续自未提交的旧文本（新文本以
 *  旧文本起头）则旧排程让位、新批立刻起步，否则排在旧批结束之后。 */
function revealSchedule(state: RevealState, text: string, count: number): RevealSchedule {
  const now = performance.now();
  const existing = state.pendingSchedules.get(text);
  if (existing) return { ...existing, now };
  let base = state.clock;
  for (const [key, schedule] of state.pendingSchedules) {
    if (text.startsWith(key)) state.pendingSchedules.delete(key);
    else base = Math.max(base, schedule.end);
  }
  const perUnit = state.rate === undefined ? DEFAULT_LEAD_MS / count : 1 / state.rate;
  const lead = clamp(
    Math.max(RATE_UNITS * perUnit, GAP_FACTOR * (state.gap ?? 0)),
    LEAD_MIN_MS,
    WINDOW_MS,
  );
  const baseTime = Math.max(base, now);
  const windowLeft = Math.max(0, now + WINDOW_MS - baseTime);
  const offset = Math.min(windowLeft, Math.max(now + lead - baseTime, OFFSET_MIN_MS));
  const interval = Math.min(MAX_INTERVAL_MS, offset / count);
  const start = Math.max(now, base + interval);
  const schedule: RevealSchedule = {
    now,
    start,
    interval,
    end: start + (count - 1) * interval,
    count,
  };
  state.pendingSchedules.set(text, schedule);
  return schedule;
}

/** 覆盖式写入节点属性；已有 style 串拼接在后。 */
function setNodeProps(node: RevealNode, props: Record<string, unknown>): void {
  const style = node.properties?.style;
  node.properties = {
    ...node.properties,
    ...props,
    ...(typeof style === 'string' && style && props.style
      ? { style: `${style};${props.style}` }
      : {}),
  };
}

function codeTextOf(node: RevealNode): string {
  if (node.type === 'text') return node.value ?? '';
  return (node.children ?? []).map(codeTextOf).join('');
}

function isMathCode(node: RevealNode): boolean {
  const className = node.properties?.className;
  return (
    Array.isArray(className) && className.some((c) => c === 'language-math' || c === 'math-inline')
  );
}

type RevealEntry =
  | { kind: 'text'; parent: RevealNode; index: number; start: number; units: string[] }
  | { kind: 'marker'; node: RevealNode; start: number }
  | { kind: 'element'; node: RevealNode; start: number };

function revealTree(state: RevealState) {
  return (tree: RevealNode): void => {
    const entries: RevealEntry[] = [];
    const chunks: string[] = [];
    let offset = 0;
    const walk = (node: RevealNode, skip: boolean) => {
      const children = node.children;
      if (!children) return;
      for (let i = 0; i < children.length; i += 1) {
        const child = children[i];
        if (child === undefined) continue;
        if (child.type === 'text') {
          const value = child.value ?? '';
          if (value.length === 0) continue;
          if (!skip) {
            entries.push({
              kind: 'text',
              parent: node,
              index: i,
              start: offset,
              units: revealUnits(value),
            });
          }
          chunks.push(value);
          offset += value.length;
          continue;
        }
        const tag = child.tagName;
        const skipping = skip || (tag !== undefined && SKIP_TAGS.has(tag)) || hasMathClass(child);
        if (!skipping && tag === 'li') entries.push({ kind: 'marker', node: child, start: offset });
        if (!skipping && tag === 'code') {
          const codeText = codeTextOf(child);
          if (codeText.length === 0) continue;
          if (!isMathCode(child)) entries.push({ kind: 'element', node: child, start: offset });
          chunks.push(codeText);
          offset += codeText.length;
          continue;
        }
        walk(child, skipping);
      }
    };
    walk(tree, false);
    const text = chunks.join('');
    state.pending.push(text);
    if (entries.length === 0) return;
    const committedAt = committedOffset(text, state.committed);
    let count = 0;
    for (const entry of entries) {
      if (entry.kind !== 'text') {
        if (entry.start >= committedAt) count += 1;
        continue;
      }
      let at = entry.start;
      for (const unit of entry.units) {
        if (at >= committedAt && unit.trim().length > 0) count += 1;
        at += unit.length;
      }
    }
    const schedule = count > 0 ? revealSchedule(state, text, count) : undefined;
    let ordinal = 0;
    const delay = () => {
      const ms = schedule ? schedule.start + ordinal * schedule.interval - schedule.now : 0;
      ordinal += 1;
      return `${ms.toFixed(1)}ms`;
    };
    const newProps = (): Record<string, unknown> => ({
      'data-zcode-reveal': 'new',
      style: `--zcode-reveal-delay:${delay()}`,
    });
    const settledProps = (): Record<string, unknown> => ({ 'data-zcode-reveal': 'settled' });
    const replacements = new Map<RevealNode, Map<number, RevealNode[]>>();
    for (const entry of entries) {
      if (entry.kind === 'marker') {
        setNodeProps(
          entry.node,
          entry.start >= committedAt
            ? { 'data-zcode-reveal-marker': 'new', style: `--zcode-reveal-marker-delay:${delay()}` }
            : { 'data-zcode-reveal-marker': 'settled' },
        );
        continue;
      }
      if (entry.kind === 'element') {
        setNodeProps(entry.node, entry.start >= committedAt ? newProps() : settledProps());
        continue;
      }
      let at = entry.start;
      const nodes: RevealNode[] = [];
      for (const unit of entry.units) {
        if (unit.trim().length === 0) nodes.push({ type: 'text', value: unit });
        else {
          nodes.push({
            type: 'element',
            tagName: 'span',
            properties: at >= committedAt ? newProps() : settledProps(),
            children: [{ type: 'text', value: unit }],
          });
        }
        at += unit.length;
      }
      if (nodes.length === 0) continue;
      let byIndex = replacements.get(entry.parent);
      if (!byIndex) {
        byIndex = new Map();
        replacements.set(entry.parent, byIndex);
      }
      byIndex.set(entry.index, nodes);
    }
    for (const [parent, byIndex] of replacements) {
      const children = parent.children;
      if (!children) continue;
      const next: RevealNode[] = [];
      for (let i = 0; i < children.length; i += 1) {
        const nodes = byIndex.get(i);
        const child = children[i];
        if (nodes) next.push(...nodes);
        else if (child) next.push(child);
      }
      parent.children = next;
    }
  };
}

/** 创建逐块独立的浮现插件实例（状态按实例隔离；组件卸载即弃）。
 *  `commit()` 在每次渲染提交后调用（useEffect 无依赖）。 */
export function createStreamingReveal(): { plugin: StreamingRevealPlugin; commit(): void } {
  const state: RevealState = {
    committed: [],
    pending: [],
    clock: -Infinity,
    arrival: -Infinity,
    pendingSchedules: new Map(),
  };
  return { plugin: () => revealTree(state), commit: () => commitReveal(state) };
}
