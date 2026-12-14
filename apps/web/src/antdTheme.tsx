// antd 主题接线（批5-1）：token 镜像 src/index.css 设计令牌（:root 浅色 /
// html[data-theme='dark'] 深色）——单一视觉来源仍是 index.css：改色先改 CSS
// 再同步此处，两处互锚。浅=默认算法，深=darkAlgorithm；跟随 html[data-theme]
// （theme.ts 只写 dataset，这里用 MutationObserver 监听，任意页 toggle 根组件
// 自动重渲染换算法）。
import { useSyncExternalStore } from 'react';
import { theme } from 'antd';
import type { ThemeConfig } from 'antd';

// 镜像 index.css :root（浅色·晨雾白×冰蓝）
const LIGHT = {
  card: '#ffffff',
  border: '#d8dfe9',
  text: '#1e2a38',
  textH: '#0d1725',
  muted: '#5d6d84',
  accent: '#0284c7',
  done: '#059669',
  error: '#dc2626',
  warn: '#ea580c',
  elevated: '#ffffff',
  rowHover: 'rgba(56, 189, 248, 0.05)',
};

// 镜像 index.css html[data-theme='dark']（深色·石墨×冰蓝）
const DARK = {
  card: '#10151d',
  border: '#1e2733',
  text: '#d9e2ec',
  textH: '#f0f5fa',
  muted: '#71829c',
  accent: '#38bdf8',
  done: '#34d399',
  error: '#f87171',
  warn: '#fb923c',
  elevated: '#12171f', // --bg-overlay
  rowHover: 'rgba(56, 189, 248, 0.07)',
};

const FONT_SANS =
  "'Plus Jakarta Sans', 'Microsoft YaHei', 'PingFang SC', 'Helvetica Neue', sans-serif";

/** antd 主题配置：跟随应用主题（index.css 令牌的 JS 镜像）。 */
export function antdTheme(t: 'light' | 'dark'): ThemeConfig {
  const c = t === 'dark' ? DARK : LIGHT;
  return {
    algorithm: t === 'dark' ? theme.darkAlgorithm : theme.defaultAlgorithm,
    token: {
      colorPrimary: c.accent,
      colorInfo: c.accent,
      colorSuccess: c.done,
      colorError: c.error,
      colorWarning: c.warn,
      colorText: c.text,
      colorTextHeading: c.textH,
      colorTextSecondary: c.muted,
      colorBorder: c.border,
      colorBorderSecondary: c.border,
      colorBgContainer: c.card,
      colorBgElevated: c.elevated,
      borderRadius: 12, // --radius
      fontFamily: FONT_SANS,
    },
    components: {
      // 管理页表格密度对齐原 .data-list-wrapper（px-4 py-2.5 ≈ 10/16）
      Table: {
        headerBg: c.card,
        headerSplitColor: 'transparent',
        rowHoverBg: c.rowHover,
        cellPaddingBlock: 10,
        cellPaddingInline: 16,
      },
      Modal: { contentBg: c.card, headerBg: c.card },
    },
  };
}

/** 跟 html[data-theme] 的 React 快照（getServerSnapshot 恒 'light'：jsdom 无初始 dataset）。 */
export function useHtmlTheme(): 'light' | 'dark' {
  const subscribe = (cb: () => void) => {
    const obs = new MutationObserver(cb);
    obs.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });
    return () => obs.disconnect();
  };
  return useSyncExternalStore(
    subscribe,
    () => (document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light'),
    () => 'light',
  );
}
