// 全工程唯一允许 import @tauri-apps/api 的位置（Global Constraints）。
import { isTauri } from '@tauri-apps/api/core';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '@/App';
import '@/index.css';

/** 桌面增强开关：仅影响 UI 增强（窗口标题、关停提示等），不影响业务逻辑分支。 */
export const desktopMode = isTauri();

const rootEl = document.getElementById('root');
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
