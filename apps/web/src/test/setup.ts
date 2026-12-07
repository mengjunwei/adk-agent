import '@testing-library/jest-dom/vitest';
import { beforeEach } from 'vitest';

// TanStack Virtual 依赖 ResizeObserver；jsdom 不实现，给恒不触发回调的 stub。
class ResizeObserverStub implements ResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = ResizeObserverStub as unknown as typeof ResizeObserver;
}

// jsdom 未实现 Element.scrollIntoView（undefined）：滚动定位类交互（轮次浮层当前项
// 居中 / 交互卡滚入视口）在测试侧 noop 化（真浏览器侧生效）。挂在 Element.prototype
// ——与组件解析路径及各测试文件的 spyOn 目标同源
if (typeof Element.prototype.scrollIntoView === 'undefined') {
  Element.prototype.scrollIntoView = function scrollIntoView(): void {};
}

// 每个测试之间清空 localStorage，避免 token/baseURL 状态串扰
beforeEach(() => {
  localStorage.clear();
});
