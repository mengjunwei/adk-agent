// 视口进入判定 hook（item 316 G7 F-3）：附件库网格卡懒加载门——卡片仅在进入
// 视口（含 rootMargin 预取带）后才把 fileId 交给 useAttachmentBlob 拉字节，
// 首屏之外的卡片不发起整包下载。
//
// jsdom / 旧环境无 IntersectionObserver：视为「已进入视口」（inView 恒 true），
// 卡片照常渲染（测试兜底）；真浏览器走观察回调，一旦命中即断开（一次性门）。
import { useEffect, useRef, useState } from 'react';

export function useInView<T extends Element = HTMLDivElement>(options?: {
  /** 预取带（缺省 '200px'） */
  rootMargin?: string;
  /** false = 不观察、直接视为可见（非懒加载卡） */
  enabled?: boolean;
}): { ref: React.RefObject<T | null>; inView: boolean } {
  const enabled = options?.enabled ?? true;
  const rootMargin = options?.rootMargin ?? '200px';
  const supported = typeof IntersectionObserver !== 'undefined';
  const ref = useRef<T | null>(null);
  // 初始即「无 IO 支持 → 视为可见」；有 IO 支持时等观察回调置 true
  const [seen, setSeen] = useState(!supported);
  useEffect(() => {
    if (!enabled || !supported || seen) return;
    const el = ref.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) setSeen(true);
      },
      { rootMargin },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [enabled, supported, seen, rootMargin]);
  return { ref, inView: !enabled || seen };
}
