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

// 每个测试之间清空 localStorage，避免 token/baseURL 状态串扰
beforeEach(() => {
  localStorage.clear();
});
