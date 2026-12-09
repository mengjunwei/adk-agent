// 状态胶囊通用组件（胶囊组重构批——对齐参照实现 composer 上沿状态胶囊组的
// 组件代码级逆向规格）：h-8 圆角胶囊（半像素发丝边 + 输入底色 + 背景模糊 +
// 柔和投影，grid 三段 [icon | label | secondary]）+ 点击弹上方 Popover（w-80、
// 视口钳制 12px）+ 组内互斥单开（context 受控 openId——多胶囊并排同时只开一枚）。
//
// 结构（参照组件类串实证）：
// - 胶囊按钮：rounded-full border-[0.5px] bg-clip-border backdrop-blur-md
//   pl-2 pr-2.5 max-w-64 gap-1.5、data-status-capsule={id}、data-state
//   open/closed；activity id 走特殊文案组装（主文案+次级同 span、tabular-nums）；
// - 隐性 label 收缩：容器 ResizeObserver + MutationObserver 实测各胶囊 label
//   宽（Range 测量），总宽溢出容器或单胶囊超 max-w 时把窄屏类 id 的 label 隐去
//   （grid 降两列、label invisible absolute 保留测量锚）；
// - Popover：Portal 到 body + fixed 按胶囊 rect 实测定位（side top 语义——
//   面板底距胶囊上沿 8px、translateY(-100%)），collisionPadding 12 等价为
//   left 钳制 [12, vw-面板宽-12]；Esc / 外点关闭（互斥 context 模式关闭即
//   setOpenId(null)）；
// - attention：置位时 scrollIntoView（nearest）——胶囊滚入可视区。
//
// 令牌映射：参照设计令牌（input/border 半像素、text-ui-base/sm、foreground-subtle、
// shadow-composer-soft、bg-hover）逐项映射本仓库主题令牌（--card/--border/
// --text/--muted/--shadow-sm/--muted hover 底）——形态同构、色值走本仓主题，
// 双主题自动适配。
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';

/** 互斥单开 context：openId = 当前开着的胶囊 id（null 全关）。多胶囊并排时
 * 开一枚即关其它——参照 composer 状态胶囊组同款交互。 */
interface StatusCapsulesContextValue {
  openId: string | null;
  setOpenId(id: string | null): void;
  /** label 收缩集（容器超宽时被隐去 label 的胶囊 id——窄屏降级） */
  hiddenLabels: string[];
}

const StatusCapsulesContext = createContext<StatusCapsulesContextValue | null>(null);

/** 取互斥 context（组外独立渲染返回 null——单胶囊自持开合态）。 */
export function useStatusCapsules(): StatusCapsulesContextValue | null {
  return useContext(StatusCapsulesContext);
}

/** label 收缩白名单（参照同款——仅计数/工具类 id 参与：activity；goal 摘要
 * 不收缩（恒 truncate 单行呈现——长目标信息量必须保住，参照白名单不含 goal）。 */
const SHRINKABLE_IDS = ['activity'];

/**
 * 胶囊组容器（composer 上沿并排位的布局壳 + 互斥单开 + label 收缩测量）：
 * 参照类串——@container min-w-0 max-w-full px-3 外层 + flex justify-center
 * gap-2 pb-4 empty:hidden 内层（data-testid=composer-status-row）。
 * children 为一枚或多枚 StatusCapsule（也可混排 GoalCard 等自持实现——它们经
 * useStatusCapsules 挂同一互斥通道）。
 */
export function StatusCapsuleGroup(props: { children: ReactNode }) {
  const [openId, setOpenId] = useState<string | null>(null);
  const rowRef = useRef<HTMLDivElement | null>(null);
  const [hiddenLabels, setHiddenLabels] = useState<string[]>([]);

  // label 收缩测量（参照组件同构）：逐胶囊 Range 实测 label 内容宽 → full 宽
  // （icon + secondary + padding + gaps）与 max-w 比；总宽溢出容器（+0.5px 容差）
  // 或单枚超自身 max-w 时，把白名单 id 集合整体记入 hiddenLabels。
  // jsdom 无布局（宽度全 0）→ 条件恒 false → 空集，测试零干扰；真浏览器生效。
  useLayoutEffect(() => {
    const row = rowRef.current;
    if (!row) return;
    const measure = () => {
      const capsules = Array.from(
        row.querySelectorAll<HTMLElement>('[data-status-capsule]'),
      );
      if (capsules.length === 0) return;
      const rowStyle = getComputedStyle(row);
      const gaps = parseFloat(rowStyle.columnGap) * Math.max(0, capsules.length - 1);
      const rows = capsules.map((el) => {
        const style = getComputedStyle(el);
        const label = el.querySelector<HTMLElement>(
          '[data-activity-summary-text], [data-capsule-label]',
        );
        // Range 实测文本内容宽（label 可能 invisible absolute——照测不误）
        let labelWidth = 0;
        if (label) {
          const range = document.createRange();
          range.selectNodeContents(
            label.hasAttribute('data-activity-summary-text')
              ? label
              : (label.firstElementChild ?? label),
          );
          // jsdom 无 Range.getBoundingClientRect（无布局引擎）——守卫跳过，
          // 宽度回落 0（收缩判定恒 false，测试零干扰；真浏览器生效）
          labelWidth =
            typeof range.getBoundingClientRect === 'function'
              ? range.getBoundingClientRect().width
              : 0;
        }
        const headWidth = el.firstElementChild?.getBoundingClientRect().width ?? 0;
        const secondaryWidth =
          el
            .querySelector<HTMLElement>(':scope > [data-status-capsule-secondary]')
            ?.getBoundingClientRect().width ?? 0;
        const pad =
          parseFloat(style.paddingLeft) +
          parseFloat(style.paddingRight) +
          parseFloat(style.borderLeftWidth) +
          parseFloat(style.borderRightWidth) +
          parseFloat(style.columnGap) * (secondaryWidth > 0 ? 2 : 1);
        return {
          id: el.dataset.statusCapsule ?? '',
          full: headWidth + secondaryWidth + labelWidth + pad,
          max: parseFloat(style.maxWidth),
        };
      });
      const total =
        rows.reduce((sum, r) => sum + Math.min(r.full, r.max || r.full), 0) + gaps;
      const overflow = rows.filter(
        (r) =>
          SHRINKABLE_IDS.includes(r.id) &&
          (total > row.clientWidth + 0.5 ||
            (Number.isFinite(r.max) && r.full > r.max + 0.5)),
      );
      const ids = overflow.map((r) => r.id);
      setHiddenLabels((prev) =>
        prev.join() === ids.join() ? prev : ids,
      );
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(row);
    const mo = new MutationObserver(measure);
    mo.observe(row, { childList: true, characterData: true, subtree: true });
    return () => {
      ro.disconnect();
      mo.disconnect();
    };
  }, []);

  const value = useMemo(
    () => ({ openId, setOpenId, hiddenLabels }),
    [openId, hiddenLabels],
  );
  return (
    <StatusCapsulesContext.Provider value={value}>
      <div className="@container min-w-0 max-w-full px-3">
        <div
          ref={rowRef}
          data-testid="composer-status-row"
          className="flex min-w-0 max-w-full items-center justify-center gap-2 pb-4 empty:hidden"
        >
          {props.children}
        </div>
      </div>
    </StatusCapsulesContext.Provider>
  );
}

export interface StatusCapsuleProps {
  /** 胶囊 id（data-status-capsule / 互斥 openId 寻址；'activity' 走计数文案组装形态） */
  id: string;
  /** 图标位（状态点/目标图标/活动波形——h-4 槽内居中） */
  icon: ReactNode;
  /** 主文案（string 时外层 title 悬浮全文） */
  label: ReactNode;
  /** 次级段（时长/失败计数——tabular-nums subtle；activity 模式与主文案同 span 前置空格） */
  secondary?: ReactNode;
  /** 语义色调（warning 黄系 / destructive 红系——胶囊文字色；缺省中性） */
  tone?: 'warning' | 'destructive';
  /** 置位时胶囊 scrollIntoView（nearest）——列表更新时滚入可视区 */
  attention?: boolean;
  /** aria-label / 无 label 文本时的可访问名 */
  ariaLabel?: string;
  /** 胶囊主按钮 data-testid（宿主测试锚——goal-capsule / subagent-activity-pill） */
  testId?: string;
  /** 主文案 span data-testid（goal-capsule-summary / subagent-activity-count） */
  labelTestId?: string;
  /** Popover 面板容器 data-testid（goal-panel——宿主测试锚） */
  panelTestId?: string;
  /** Popover 内容（null/undefined 不弹面板——纯展示胶囊） */
  children?: ReactNode;
}

/** h-8 状态胶囊（参照组件逆向规格落地）：grid 三段圆角胶囊 + 点击弹上方
 * Popover；组内互斥单开（context 受控），组外独立渲染自持开合态。 */
export function StatusCapsule(props: StatusCapsuleProps) {
  const { id, icon, label, secondary, tone, ariaLabel, testId, labelTestId, panelTestId } = props;
  const ctx = useStatusCapsules();
  // 开合态：组内受控（openId 寻址互斥）/ 组外自持
  const [localOpen, setLocalOpen] = useState(false);
  const open = ctx ? ctx.openId === id : localOpen;
  const setOpen = useCallback(
    (next: boolean) => {
      if (ctx) ctx.setOpenId(next ? id : null);
      else setLocalOpen(next);
    },
    [ctx, id],
  );
  // label 收缩（容器测量派生——超宽降级两列）
  const hidden = ctx?.hiddenLabels.includes(id) ?? false;

  // 定位 + 外点/Esc 关闭（Popover 开启期挂）
  const anchorRef = useRef<HTMLButtonElement | null>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  useEffect(() => {
    if (!open) return;
    const rect = anchorRef.current?.getBoundingClientRect();
    if (rect) {
      // side top + collisionPadding 12 等价：面板宽 w-80（320px），左右钳制
      // 12px 视口边距，面板底距胶囊上沿 8px（translateY(-100%) 定位语义）
      const PANEL_W = 320;
      const vw = window.innerWidth;
      const left = Math.min(
        Math.max(rect.right - PANEL_W, 12),
        Math.max(12, vw - PANEL_W - 12),
      );
      setPos({ left, top: rect.top - 8 });
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node | null;
      if (panelRef.current?.contains(t) || anchorRef.current?.contains(t)) return;
      setOpen(false);
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('mousedown', onDown);
    return () => {
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('mousedown', onDown);
    };
  }, [open, setOpen]);

  // attention：置位滚入可视区（nearest——不整页跳）
  useEffect(() => {
    if (!props.attention) return;
    anchorRef.current?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [props.attention]);

  const isActivity = id === 'activity';
  const toneClass = tone === 'warning' ? 'text-[var(--warn)]' : tone === 'destructive' ? 'text-[var(--error)]' : '';

  return (
    <>
      <button
        type="button"
        ref={anchorRef}
        data-testid={testId}
        data-status-capsule={id}
        data-state={props.children ? (open ? 'open' : 'closed') : undefined}
        aria-haspopup={props.children ? 'dialog' : undefined}
        aria-expanded={props.children ? open : undefined}
        aria-label={ariaLabel ?? (typeof label === 'string' ? label : undefined)}
        title={typeof label === 'string' ? label : undefined}
        onClick={() => (props.children ? setOpen(!open) : undefined)}
        className={`relative grid h-8 min-w-min max-w-64 shrink cursor-pointer items-center gap-1.5 rounded-full border-[0.5px] border-[var(--border)] bg-[var(--card)] bg-clip-border pl-2 pr-2.5 text-xs text-[var(--text)] shadow-[var(--shadow-sm)] backdrop-blur-md transition-colors hover:border-[var(--border-hover)] ${hidden ? 'grid-cols-[auto_auto] shrink-0' : secondary != null && !isActivity ? 'grid-cols-[auto_minmax(0,1fr)_auto]' : 'grid-cols-[auto_minmax(0,1fr)]'} ${toneClass}`}
      >
        <span
          className={`flex h-4 shrink-0 items-center justify-center ${isActivity ? 'min-w-4' : 'w-4'}`}
          aria-hidden="true"
        >
          {icon}
        </span>
        {isActivity ? (
          // activity 计数形态：主文案+次级同 span（whitespace-nowrap 整体不折行，
          // tabular-nums 计数稳定；次级前置空格 + subtle 小字）
          <span
            data-activity-summary-text
            className="whitespace-nowrap text-xs tabular-nums text-[var(--text)]"
          >
            <span data-capsule-label data-testid={labelTestId}>{label}</span>
            {secondary != null ? (
              <>
                {' '}
                <span data-status-capsule-secondary className="text-xs text-[var(--muted)]">
                  {secondary}
                </span>
              </>
            ) : null}
          </span>
        ) : (
          <>
            <span
              data-capsule-label
              data-testid={labelTestId}
              className={
                hidden
                  ? 'pointer-events-none invisible absolute w-max whitespace-nowrap'
                  : 'min-w-0 truncate text-left'
              }
            >
              {label}
            </span>
            {secondary != null ? (
              <span
                data-status-capsule-secondary
                className="flex shrink-0 items-center gap-1 text-xs tabular-nums text-[var(--muted)]"
              >
                {secondary}
              </span>
            ) : null}
          </>
        )}
      </button>
      {open && pos && props.children
        ? createPortal(
            <div
              ref={panelRef}
              data-testid={panelTestId}
              data-status-capsule-content={id}
              role="dialog"
              aria-label={ariaLabel ?? (typeof label === 'string' ? label : undefined)}
              className="fixed z-50"
              style={{ left: pos.left, top: pos.top, transform: 'translateY(-100%)' }}
            >
              {/* Popover 面板（w-80 + 视口双钳 max-w + 60vh 上限滚动 + rounded-xl
                  p-2——参照 composer-status-popover 类串等价映射） */}
              <div className="flex max-h-[60vh] w-80 max-w-[calc(100vw-1.5rem)] flex-col overflow-y-auto rounded-xl border border-[var(--border)] bg-[var(--card)] p-2 shadow-[var(--shadow)]">
                {props.children}
              </div>
            </div>,
            document.body,
          )
        : null}
    </>
  );
}
