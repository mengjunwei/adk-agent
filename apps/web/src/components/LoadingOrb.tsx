import { useEffect, useRef } from 'react';

// 工作中行图标（移植参照实现 Rpn）：105 个点分布在斐波那契球面上绕竖轴旋转
// （2500ms 一圈），每 8240ms 一个循环里球面会聚成一个点阵字形再散开
// （5000ms 球面 → 1296ms 聚拢 → 864ms 保持 → 792ms 散开 → 球面）。位移动画
// 逐帧直写 SVG 属性（不走 React 状态）；prefers-reduced-motion 下停在字形。

/** 字形目标点（20×20 视箱内的坐标）。 */
const GLYPH = [
  [3, 4],
  [5, 4],
  [7, 4],
  [9, 4],
  [13, 4],
  [15, 4],
  [17, 4],
  [11, 6],
  [13, 6],
  [15, 6],
  [9, 8],
  [11, 8],
  [13, 8],
  [9, 10],
  [11, 10],
  [7, 12],
  [9, 12],
  [11, 12],
  [5, 14],
  [7, 14],
  [9, 14],
  [3, 16],
  [5, 16],
  [7, 16],
  [11, 16],
  [13, 16],
  [15, 16],
  [17, 16],
] as const;

const POINT_COUNT = 105;
const LOOP_MS = 8240;
const REVOLVE_MS = 2500;
/** 三次缓入缓出。 */
const easeInOut = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

/** 球面点：[x, y, z]（y 从 +1 到 −1）。 */
const SPHERE: readonly (readonly [number, number, number])[] = Array.from(
  { length: POINT_COUNT },
  (_, t) => {
    const y = 1 - (t / (POINT_COUNT - 1)) * 2;
    const r = Math.sqrt(Math.max(0, 1 - y * y));
    const theta = Math.PI * (3 - Math.sqrt(5)) * t;
    return [Math.cos(theta) * r, y, Math.sin(theta) * r];
  },
);
/** 点下标 → 字形目标点。 */
const TARGETS = new Map<number, readonly [number, number]>(
  GLYPH.map((xy, k) => [Math.floor((k * POINT_COUNT) / GLYPH.length), xy]),
);

/** 循环相位 0..1（0 = 球面，1 = 字形）。 */
function morphOf(elapsed: number): number {
  if (elapsed < 5000) return 0;
  if (elapsed < 6296) return easeInOut((elapsed - 5000) / 1296);
  if (elapsed < 7160) return 1;
  if (elapsed < 7952) return 1 - easeInOut((elapsed - 7160) / 792);
  return 0;
}

export function LoadingOrb() {
  const groupRef = useRef<SVGGElement>(null);
  useEffect(() => {
    const group = groupRef.current;
    if (!group) return;
    const circles = Array.from(group.querySelectorAll('circle'));
    if (circles.length === 0) return;
    const set = (el: SVGCircleElement, cx: number, cy: number, opacity: number) => {
      el.setAttribute('cx', cx.toFixed(2));
      el.setAttribute('cy', cy.toFixed(2));
      el.setAttribute('opacity', opacity.toFixed(2));
    };
    const mq =
      typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-reduced-motion: reduce)')
        : null;
    let raf = 0;
    let startedAt = performance.now();
    const frame = (now: number) => {
      const morph = morphOf((now - startedAt) % LOOP_MS);
      const theta = (now / REVOLVE_MS) * Math.PI * 2;
      const cos = Math.cos(theta);
      const sin = Math.sin(theta);
      const count = circles.length;
      circles.forEach((el, n) => {
        const p = SPHERE[n];
        if (!p) return;
        const [x, y, z] = p;
        const target = TARGETS.get(n);
        const sx = 10 + 8.5 * (x * cos + z * sin);
        const sy = 10 - 8.5 * y;
        const depth = (-x * sin + z * cos + 1) / 2;
        const baseOpacity = n % 3 === 0 ? 0.35 + 0.6 * depth : 0;
        const g =
          morph === 0 || morph === 1
            ? morph
            : Math.max(0, Math.min(1, morph + (n / count - 0.5) * 0.06));
        const [tx, ty] = target ?? [sx, sy];
        const dx = tx - sx;
        const dy = ty - sy;
        const len = Math.hypot(dx, dy) || 1;
        // 弧线偏移：聚拢 / 散开途中沿垂直方向让开，避免直线穿插
        const arc = Math.sin(Math.PI * g) * 0.45 * (n % 2 ? 1 : -1);
        const cx = sx + dx * g - (dy / len) * arc;
        const cy = sy + dy * g + (dx / len) * arc;
        set(el, cx, cy, baseOpacity + ((target ? 1 : 0) - baseOpacity) * g);
      });
      raf = window.requestAnimationFrame(frame);
    };
    const sync = () => {
      window.cancelAnimationFrame(raf);
      if (mq?.matches) {
        // 减弱动效：静止字形（目标点全亮，其余点收在中心不显示）
        circles.forEach((el, n) => {
          const [x, y] = TARGETS.get(n) ?? [10, 10];
          set(el, x, y, TARGETS.has(n) ? 1 : 0);
        });
        return;
      }
      startedAt = performance.now();
      raf = window.requestAnimationFrame(frame);
    };
    sync();
    mq?.addEventListener('change', sync);
    return () => {
      window.cancelAnimationFrame(raf);
      mq?.removeEventListener('change', sync);
    };
  }, []);

  return (
    <svg
      viewBox="0 0 20 20"
      width={20}
      height={20}
      className="shrink-0 overflow-visible text-[var(--muted)]"
      style={{ filter: 'drop-shadow(0 0 0.2px color-mix(in srgb, currentColor 25%, transparent))' }}
      aria-hidden="true"
      data-testid="working-orb"
    >
      <g ref={groupRef} fill="currentColor">
        {SPHERE.map((_, n) => {
          const t = TARGETS.get(n);
          return <circle key={n} cx={t?.[0] ?? 10} cy={t?.[1] ?? 10} r={0.5} opacity={t ? 1 : 0} />;
        })}
      </g>
    </svg>
  );
}
