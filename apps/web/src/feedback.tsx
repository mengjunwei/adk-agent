// 全局反馈桥（批5-1）：三套 toast 归一为 antd message（App.useApp 实例绑模块级
// 桥——页面保持模块级调用 msg.success(…)，事件处理器/非组件上下文零成本，且经
// ConfigProvider 主题/locale，无静态方法双根问题）。
// 退役对应物：ui-feedback 的 toast/Toaster/resetToasts（双色 store）、toast.tsx
// （四色 ToastHost，实质死挂载已退役删除）。四色语义：success/warning/error/info。
import { useEffect } from 'react';
import type { MessageInstance } from 'antd/es/message/interface';
import { App } from 'antd';

type FeedbackApi = Pick<MessageInstance, 'success' | 'warning' | 'error' | 'info' | 'destroy'>;

let api: FeedbackApi | null = null;

/** 根部挂一次（<FeedbackBinder/> 在 ThemedProviders 内）：绑定 App.useApp() 的
 * message 实例进模块级桥（effect 期绑定，渲染期零副作用）。 */
export function FeedbackBinder(): null {
  const { message } = App.useApp();
  useEffect(() => {
    api = message;
  }, [message]);
  return null;
}

/** 四色反馈（对齐 index.css 状态色语义）。 */
export const msg = {
  success: (text: string) => api?.success(text),
  warning: (text: string) => api?.warning(text),
  error: (text: string) => api?.error(text),
  info: (text: string) => api?.info(text),
};

/** 测试复位（用例间防泄漏；替代 resetToasts/clearToasts）。 */
export function resetFeedback(): void {
  api?.destroy();
}
