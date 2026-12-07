import { useEffect, useState } from 'react';

/**
 * 主题接线（视觉系统批补全）：令牌体系已含浅色默认 + `html[data-theme='dark']`
 * 深色覆盖位，但此前无任何设置点——深色主题不可达（真机用户反馈"没啥变化"
 * 的既视感来源：恒浅色）。本 hook 承担三点：
 * ① 默认跟随系统 `prefers-color-scheme`；
 * ② 切换写 `document.documentElement.dataset.theme` + localStorage 持久化；
 * ③ 会话间记忆（'adk.theme'，缺省 null = 跟随系统）。
 */
const THEME_KEY = 'adk.theme';
export type Theme = 'light' | 'dark';

function systemTheme(): Theme {
  return typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-color-scheme: dark)').matches
    ? 'dark'
    : 'light';
}

function applyTheme(t: Theme) {
  document.documentElement.dataset.theme = t;
}

export function useTheme(): { theme: Theme; toggle: () => void } {
  const [theme, setTheme] = useState<Theme>(() => {
    const saved = localStorage.getItem(THEME_KEY);
    return saved === 'dark' || saved === 'light' ? saved : systemTheme();
  });
  useEffect(() => {
    applyTheme(theme);
  }, [theme]);
  return {
    theme,
    toggle: () => {
      const next: Theme = theme === 'dark' ? 'light' : 'dark';
      localStorage.setItem(THEME_KEY, next);
      setTheme(next);
    },
  };
}
