// 5k 消息渲染冒烟守卫：防虚拟滚动无限循环/内存爆炸回归（进常规 test 套件）。
// 断言语义：jsdom 下 5k 条数据首次渲染只挂载视口内子集——DOM 节点数有界。
import { render } from '@testing-library/react';
import { beforeAll, describe, expect, it } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { UiItem } from '@/state/chat';

// jsdom 无布局引擎：滚动容器 clientWidth/clientHeight 恒 0，TanStack Virtual 挂载后
// 首次量测（getRect）会把视口裁成 0 高（initialRect 被覆盖）→ 无可见虚拟行；
// 同时 offsetHeight 恒 0（virtual-core 同步量测路径读 offsetHeight），measureElement
// 对 5k 行逐一 resizeItem(0) → notify → setState 震荡触发 React
// "Maximum update depth exceeded"（即本冒烟守卫要防的无限循环回归形态）。
// 偏差登记：brief 代码未含此 stub；与 ChatPage.test 同款手法补非零视口，并把
// 行高量测 stub 为恒等于 estimateSize（96px）——resizeItem 无尺寸变化则 notify
// 循环收敛（vitest 文件级环境隔离，仅本文件生效）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
    configurable: true,
    value: 96, // 与 MessageList estimateSize 一致，量测稳定
  });
});

describe('5k 消息渲染冒烟', () => {
  it('虚拟滚动下 5k 消息首次渲染只挂载视口内子集（DOM 节点有界）', () => {
    const items: UiItem[] = Array.from({ length: 5000 }, (_, i) => ({
      kind: 'message' as const,
      id: `m-${i}`,
      role: (i % 2 === 0 ? 'user' : 'assistant') as 'user' | 'assistant',
      text: `消息 ${i}`,
    }));
    const { container, unmount } = render(<MessageList items={items} />);
    const rows = container.querySelectorAll('[data-index]');
    // 5k 条只允许挂载百级（视口 600px / 估算 96px + overscan 10）
    expect(rows.length).toBeGreaterThan(0);
    expect(rows.length).toBeLessThan(200);
    unmount();
  });
});
