// 长会话性能基准（设计 §4.2 渲染链验收：5k 消息）。
// 运行：pnpm --filter web exec vitest bench --run
// CI 标注：bench 文件已被 vitest test include 排除（vite.config.ts test.exclude），
// 常规 `vitest --run` 不执行本文件；CI 基准步骤在计划 5 Task 15 落地。
// API 偏差登记（vitest 5.1.2）：brief 采用 vitest 4 的顶层 `bench` 导入，vitest 5 已
// 移除顶层导出——bench 改为 test context fixture（test 解构 { bench } + registration.run()）。
import { render } from '@testing-library/react';
import { beforeAll, test } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { UiItem } from '@/state/chat';

// jsdom 无布局引擎，虚拟滚动量测受限——与 render.smoke.test.tsx 同款 stub
// （vitest 文件级环境隔离，仅本文件生效；原理详见冒烟测试文件头注释）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
    configurable: true,
    value: 96, // 与 MessageList estimateSize 一致，量测稳定
  });
});

function buildItems(count: number): UiItem[] {
  const items: UiItem[] = [];
  for (let i = 0; i < count; i += 1) {
    if (i % 5 === 4) {
      items.push({
        kind: 'tool',
        id: `bt-${i}`,
        callId: `c-${i}`,
        tool: 'code_write',
        status: 'ok',
        summary: '写入完成',
      });
    } else {
      items.push({
        kind: 'message',
        id: `bm-${i}`,
        role: i % 2 === 0 ? 'user' : 'assistant',
        text: `第 ${i} 条消息：包含一段普通文本与 **markdown** 片段。`,
      });
    }
  }
  return items;
}

test('长会话渲染基准', async ({ bench }) => {
  const result = await bench('render-5k-messages', () => {
    const { unmount } = render(<MessageList items={buildItems(5000)} />);
    unmount();
  }).run();
  // vitest 5.1.2 默认 reporter 不渲染 context.bench 结果表；打印一行简明基线
  // 供记录（bench 模式下 console 需 --disableConsoleIntercept 才显示）
  const ms = (v: number) => v.toFixed(2);
  console.log(
    `[bench] render-5k-messages（jsdom 挂载+卸载 5k 完整渲染树）：` +
      `mean=${ms(result.latency.mean)}ms p50=${ms(result.latency.p50)}ms ` +
      `p99=${ms(result.latency.p99)}ms 样本=${result.latency.samplesCount}`,
  );
});
