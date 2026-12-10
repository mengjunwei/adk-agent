// 流式正文逐词浮现（参照 gXt 一组）：单元切分 / 新旧判定 / 排程与提交 / 跳过区。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createStreamingReveal, revealUnits, type RevealNode } from '@/utils/streamingReveal';

function text(value: string): RevealNode {
  return { type: 'text', value };
}
function el(
  tagName: string,
  children: RevealNode[],
  properties?: Record<string, unknown>,
): RevealNode {
  return { type: 'element', tagName, children, ...(properties ? { properties } : {}) };
}
function root(children: RevealNode[]): RevealNode {
  return { type: 'root', children };
}
function para(...values: string[]): RevealNode {
  return root([el('p', values.map(text))]);
}
function flatText(node: RevealNode): string {
  return node.type === 'text' ? (node.value ?? '') : (node.children ?? []).map(flatText).join('');
}
/** 文档顺序收集带浮现标记的节点 → 「文本:状态:延迟毫秒」（无延迟为空串）。 */
function marks(tree: RevealNode): string[] {
  const out: string[] = [];
  const visit = (node: RevealNode) => {
    const state = node.properties?.['data-zcode-reveal'];
    if (state !== undefined) {
      const delay = /--zcode-reveal-delay:(-?[\d.]+)ms/.exec(String(node.properties?.style ?? ''));
      out.push(
        `${flatText(node)}:${String(state)}:${delay?.[1] === undefined ? '' : String(Number(delay[1]))}`,
      );
    }
    node.children?.forEach(visit);
  };
  visit(tree);
  return out;
}

let now = 1000;
beforeEach(() => {
  now = 1000;
  vi.spyOn(performance, 'now').mockImplementation(() => now);
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('revealUnits（参照 rXt：词粒度 + 中日文单字）', () => {
  it('西文按 Intl 分词、空白单独成元、标点各成一元', () => {
    expect(revealUnits('Hello world, hi')).toEqual(['Hello', ' ', 'world', ',', ' ', 'hi']);
    expect(revealUnits('well-known 3.14')).toEqual(['well', '-', 'known', ' ', '3.14']);
  });

  it('中日文按单字切开（词粒度不够细）', () => {
    expect(revealUnits('你好世界')).toEqual(['你', '好', '世', '界']);
    expect(revealUnits('使用 React 框架')).toEqual(['使', '用', ' ', 'React', ' ', '框', '架']);
  });
});

describe('streamingReveal 插件：新旧单元标记', () => {
  it('首次渲染：非空白单元全部 new，延迟按单元递增；空白保持裸文本不占延迟位', () => {
    const reveal = createStreamingReveal();
    const tree = para('Hello world');
    reveal.plugin()(tree);
    expect(marks(tree)).toEqual(['Hello:new:0', 'world:new:40']);
    const p = tree.children?.[0]?.children ?? [];
    expect(p.map((node) => node.type)).toEqual(['element', 'text', 'element']);
    expect(p[1]).toEqual(text(' '));
    expect(p[0]).toMatchObject({
      tagName: 'span',
      properties: { 'data-zcode-reveal': 'new', style: '--zcode-reveal-delay:0.0ms' },
      children: [text('Hello')],
    });
  });

  it('提交后续写：快照长度之内 settled，只标新到的词', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('Hello world'));
    reveal.commit();
    now = 1100;
    const next = para('Hello world again');
    reveal.plugin()(next);
    expect(marks(next)).toEqual(['Hello:settled:', 'world:settled:', 'again:new:0']);
    expect(((next.children?.[0] as RevealNode).children?.[0] as RevealNode).properties).toEqual({
      'data-zcode-reveal': 'settled',
    });
  });

  it('文本未变再渲染：全部 settled、不出排程', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('Hello world'));
    reveal.commit();
    const again = para('Hello world');
    reveal.plugin()(again);
    expect(marks(again)).toEqual(['Hello:settled:', 'world:settled:']);
  });

  it('改写（不延续任何快照）：整块重新按 new 浮现', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('Hello world'));
    reveal.commit();
    now = 1100;
    const rewritten = para('Goodbye world');
    reveal.plugin()(rewritten);
    expect(marks(rewritten)).toEqual(['Goodbye:new:0', 'world:new:40']);
  });

  it('快照尾部残留的收尾语法（未闭合的 **）不算未浮现', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('Hi there **'));
    reveal.commit();
    now = 1100;
    // 语法闭合后 ** 变成 strong：之前的正文仍是已浮现，新进来的词才 new
    const closed = root([el('p', [text('Hi there '), el('strong', [text('x')])])]);
    reveal.plugin()(closed);
    expect(marks(closed)).toEqual(['Hi:settled:', 'there:settled:', 'x:new:0']);
  });

  it('一次新增超过增量上限：不算延续，整块按新浮现', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('seed'));
    reveal.commit();
    const jump = para(`seed ${'word '.repeat(200)}`);
    reveal.plugin()(jump);
    expect(marks(jump)[0]).toMatch(/^seed:new:/);
  });
});

describe('streamingReveal 插件：跳过区与行内元素', () => {
  it('pre / svg 内部不切分；行内码整体一个单元；公式码不动', () => {
    const reveal = createStreamingReveal();
    const tree = root([
      el('p', [
        text('Run '),
        el('code', [text('npm i')]),
        text(' ok '),
        el('code', [text('x^2')], { className: ['language-math'] }),
      ]),
      el('pre', [el('code', [text('const a = 1')])]),
      el('svg', [el('title', [text('图')])]),
    ]);
    reveal.plugin()(tree);
    // 3 个新单元：30ms/单元 = 90ms 引导，被「至少 6 个单元的到达时间」（60ms）
    // 拉低后由下限 80ms 托底 → 间隔 26.7ms
    expect(marks(tree)).toEqual(['Run:new:0', 'npm i:new:26.7', 'ok:new:53.3']);
    // 代码块 / SVG 内部原样
    expect(tree.children?.[1]).toEqual(el('pre', [el('code', [text('const a = 1')])]));
    expect(tree.children?.[2]).toEqual(el('svg', [el('title', [text('图')])]));
    // 公式码不带浮现标记（切分后 p 下第 7 个节点）
    const p = tree.children?.[0]?.children ?? [];
    expect(p[6]).toEqual(el('code', [text('x^2')], { className: ['language-math'] }));
  });

  it('跳过区文本仍计入块文本：代码块之后再续写，前文照旧判新旧', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(root([el('p', [text('a b')]), el('pre', [el('code', [text('x = 1')])])]));
    reveal.commit();
    now = 1100;
    const more = root([
      el('p', [text('a b')]),
      el('pre', [el('code', [text('x = 1')])]),
      el('p', [text('c')]),
    ]);
    reveal.plugin()(more);
    expect(marks(more)).toEqual(['a:settled:', 'b:settled:', 'c:new:0']);
  });

  it('已有属性的节点：浮现属性合入、style 串拼接', () => {
    const reveal = createStreamingReveal();
    const tree = root([
      el('p', [text('a'), el('code', [text('b')], { style: 'color:red', id: 'k' })]),
    ]);
    reveal.plugin()(tree);
    const code = (tree.children?.[0] as RevealNode).children?.[1] as RevealNode;
    expect(code.properties).toMatchObject({
      id: 'k',
      style: 'color:red;--zcode-reveal-delay:40.0ms',
    });
  });

  it('列表项的项目符号同步排延迟（占一个延迟位）；提交后 settled', () => {
    const reveal = createStreamingReveal();
    const item = () => root([el('ul', [el('li', [el('p', [text('one')])])])]);
    const tree = item();
    reveal.plugin()(tree);
    const li = (tree.children?.[0] as RevealNode).children?.[0] as RevealNode;
    expect(li.properties).toMatchObject({
      'data-zcode-reveal-marker': 'new',
      style: '--zcode-reveal-marker-delay:0.0ms',
    });
    // 项目符号先占第 0 位：首单元错后一位
    expect(marks(tree)).toEqual(['one:new:40']);
    reveal.commit();
    const again = item();
    reveal.plugin()(again);
    expect(marks(again)).toEqual(['one:settled:']);
    expect(((again.children?.[0] as RevealNode).children?.[0] as RevealNode).properties).toEqual({
      'data-zcode-reveal-marker': 'settled',
    });
  });
});

describe('streamingReveal 插件：排程与提交（参照 mXt / lXt）', () => {
  /** 只取带延迟的新单元 → 延迟毫秒数序列 */
  const delays = (tree: RevealNode) =>
    marks(tree)
      .filter((row) => row.includes(':new:'))
      .map((row) => Number(row.split(':')[2]));

  it('同一块文本未提交时再渲染：沿用原排程（延迟随时间流逝减小）', () => {
    const reveal = createStreamingReveal();
    const first = para('one two three');
    reveal.plugin()(first);
    // 3 个新单元：引导 80ms（下限托底）→ 间隔 26.7ms
    expect(delays(first)).toEqual([0, 26.7, 53.3]);
    now = 1050;
    const again = para('one two three');
    reveal.plugin()(again);
    expect(delays(again)).toEqual([-50, -23.3, 3.3]);
  });

  it('未提交的旧文本被新文本延续：旧排程让位，新批立刻起步', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('one two'));
    now = 1010;
    const next = para('one two three');
    reveal.plugin()(next);
    expect(delays(next)[0]).toBe(0);
  });

  it('另一块文本的新批排在上一批结束之后', () => {
    const reveal = createStreamingReveal();
    // 批 A：2 单元、间隔 40 → 1040 结束（未提交）
    reveal.plugin()(para('one two'));
    now = 1010;
    const other = para('aaa bbb');
    reveal.plugin()(other);
    // 基准 1040：引导 90ms（2 单元 × 30ms）→ 60ms 后起步、间隔 30 → 延迟 60 / 90
    expect(delays(other)).toEqual([60, 90]);
  });

  it('上一批还没铺完时又来新词：新单元顺延到上一批结束之后', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('Hello world'));
    reveal.commit();
    const next = para('Hello world again');
    reveal.plugin()(next);
    // 上一批 1040 结束：新单元 1080 起 → 距此刻 80ms
    expect(delays(next)).toEqual([80]);
  });

  it('提交更新到达速率：慢速到达的批次铺得更开', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('x'));
    reveal.commit();
    now = 1100;
    reveal.plugin()(para('x y'));
    reveal.commit();
    // 间隔 100ms / 1 单元 → 速率 .01：每单元 100ms → 引导触顶 250ms → 间隔 25ms
    now = 1200;
    const batch = para('x y a b c d e f g h i j');
    reveal.plugin()(batch);
    expect(delays(batch)).toEqual([0, 25, 50, 75, 100, 125, 150, 175, 200, 225]);
  });

  it('提交间隔过长（停顿）不计入速率', () => {
    const reveal = createStreamingReveal();
    reveal.plugin()(para('x'));
    reveal.commit();
    now = 1500;
    reveal.plugin()(para('x y'));
    reveal.commit();
    now = 1600;
    const batch = para('x y a b c d e f g h i j');
    reveal.plugin()(batch);
    // 速率仍未知：10 单元铺 30ms → 引导下限 80ms → 间隔 8ms
    expect(delays(batch)).toEqual([0, 8, 16, 24, 32, 40, 48, 56, 64, 72]);
  });

  it('已提交快照只保留最近 16 条：更早的块再渲染按新浮现', () => {
    const reveal = createStreamingReveal();
    for (let i = 1; i <= 17; i += 1) {
      now = 1000 + i * 100;
      reveal.plugin()(para(`block ${i}`));
      reveal.commit();
    }
    now = 3000;
    const evicted = para('block 1');
    reveal.plugin()(evicted);
    expect(marks(evicted)).toEqual(['block:new:0', '1:new:40']);
    const kept = para('block 17');
    reveal.plugin()(kept);
    expect(marks(kept)).toEqual(['block:settled:', '17:settled:']);
  });
});
