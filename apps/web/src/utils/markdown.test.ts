// 流式换行规整纯函数测试（port 参照实现 normalizeStreamingNewlines 的行为锁定）。
import { describe, expect, it } from 'vitest';
import { normalizeStreamingNewlines } from '@/utils/markdown';

describe('normalizeStreamingNewlines 流式换行规整（审计 P2）', () => {
  it('CJK 正文行合并直连（token 间夹带 \\n 的逐字断行根治）', () => {
    expect(normalizeStreamingNewlines('值\n已\n设置')).toBe('值已设置');
    // CJK-CJK 直连、CJK-英文交界补空格（同一文本两种拼接口径并存）
    expect(normalizeStreamingNewlines('生命周期是\nRust 的核心概念，\n它决定引用有效性')).toBe(
      '生命周期是 Rust 的核心概念，它决定引用有效性',
    );
  });

  it('英文正文行合并补空格', () => {
    expect(normalizeStreamingNewlines('hello\nworld')).toBe('hello world');
  });

  it('CJK-英文交界补空格（不粘连）', () => {
    expect(normalizeStreamingNewlines('使用 Rust\n编写')).toBe('使用 Rust 编写');
  });

  it('空行保留（段落边界不合并）', () => {
    expect(normalizeStreamingNewlines('第一段\n\n第二段')).toBe('第一段\n\n第二段');
  });

  it('标题/列表/引用/表格结构行保留，不与正文合并', () => {
    expect(normalizeStreamingNewlines('开头正文\n## 标题\n正文二\n- 列表项')).toBe(
      '开头正文\n## 标题\n正文二\n- 列表项',
    );
    expect(normalizeStreamingNewlines('> 引用行\n正文')).toBe('> 引用行\n正文');
    expect(normalizeStreamingNewlines('a | b\n正文')).toBe('a | b\n正文');
    expect(normalizeStreamingNewlines('1. 有序列表\n正文')).toBe('1. 有序列表\n正文');
  });

  it('代码栅栏内原样保留（内部 \\n 不合并、栅栏开关闭合理整）', () => {
    expect(normalizeStreamingNewlines('```rust\nfn a() {\n    b();\n}\n```\n后记正文')).toBe(
      '```rust\nfn a() {\n    b();\n}\n```\n后记正文',
    );
    // 正文与代码栅栏之间的行不合并（栅栏行是边界）
    expect(normalizeStreamingNewlines('前置说明\n```js\ncode()\n```')).toBe(
      '前置说明\n```js\ncode()\n```',
    );
  });

  it('空文本与单行原样（防御空串）', () => {
    expect(normalizeStreamingNewlines('')).toBe('');
    expect(normalizeStreamingNewlines('单行正文')).toBe('单行正文');
  });

  it('分隔线行保留不合并', () => {
    expect(normalizeStreamingNewlines('上文\n---\n下文')).toBe('上文\n---\n下文');
  });
});
