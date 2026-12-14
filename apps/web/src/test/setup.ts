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

// 批5-1：antd 组件（Table/Modal/Grid 等）依赖 window.matchMedia 做响应式断点；
// jsdom 不实现——恒不匹配的 stub（单测不触发布点行为，真浏览器侧生效）。
if (typeof window.matchMedia === 'undefined') {
  window.matchMedia = ((query: string): MediaQueryList => {
    const mql = {
      matches: false,
      media: query,
      onchange: null,
      addListener() {},
      removeListener() {},
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent: () => false,
    };
    return mql as unknown as MediaQueryList;
  }) as typeof window.matchMedia;
}

// 批5-1：rc-motion 按样式表 transition 支持度决定动效路径——jsdom 无样式引擎，
// 退场动画的 transitionend 永不触发且 deadline 解析不到 → Modal 关闭后内容不卸载
// （destroyOnHidden 失效）。拔掉样式原型的 transition 访问器，让 rc-motion 判定
// 不支持动效走同步关闭路径（真浏览器侧不受影响）。
const styleProto = Object.getPrototypeOf(document.createElement('div').style) as Record<string, unknown>;
for (const k of ['transition', 'WebkitTransition', 'MozTransition', 'MsTransition', 'OTransition']) {
  try {
    delete styleProto[k];
  } catch {
    // 不可配置的绑定则保留（动效退场仅在涉及 Modal 关闭断言的用例有影响）
  }
}

// 每个测试之间清空 localStorage，避免 token/baseURL 状态串扰
beforeEach(() => {
  localStorage.clear();
});
