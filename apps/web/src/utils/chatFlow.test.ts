// 会话流渲染编排纯函数测试：噪声过滤 + 相邻折叠分组边界。
import { describe, expect, it } from 'vitest';
import { deriveRenderItems } from '@/utils/chatFlow';
import type { UiItem } from '@/state/chat';

function tool(
  id: string,
  name: string,
  status: 'running' | 'ok' | 'failed' | 'unknown' = 'ok',
): UiItem {
  return { kind: 'tool', id, callId: id, tool: name, status, summary: '' };
}
function msg(id: string, role: 'user' | 'assistant', text: string): UiItem {
  return { kind: 'message', id, role, text };
}

describe('deriveRenderItems 分组派生', () => {
  it('连续可分组工具合并 toolGroup，组 key 取组首项 id', () => {
    const items = [tool('t1', 'read_file'), tool('t2', 'shell'), tool('t3', 'grep_files')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(1);
    expect(out[0]?.kind).toBe('toolGroup');
    if (out[0]?.kind === 'toolGroup') {
      expect(out[0].items).toHaveLength(3);
      expect(out[0].key).toBe('t1');
    }
  });

  it('非工具项断开分组边界（不相邻不合并）', () => {
    const items = [tool('t1', 'shell'), msg('m1', 'assistant', '说明'), tool('t2', 'shell')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });

  it('独立工具（ask_user/screenshot）不入组且断开边界', () => {
    const items = [tool('t1', 'shell'), tool('t2', 'ask_user'), tool('t3', 'shell')];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });

  it('噪声工具整条过滤（env_probe / get_context_remaining），其余保留', () => {
    const items = [
      tool('t1', 'env_probe'),
      tool('t2', 'shell'),
      tool('t3', 'get_context_remaining'),
      tool('t4', 'read_file'),
    ];
    const out = deriveRenderItems(items);
    // t2/t4 相邻（噪声过滤后）合并一组
    expect(out).toHaveLength(1);
    if (out[0]?.kind === 'toolGroup') expect(out[0].items.map((i) => i.id)).toEqual(['t2', 't4']);
  });

  it('分隔条/审批回放/错误项按单项透传', () => {
    const items: UiItem[] = [
      { kind: 'divider', id: 'd1', variant: 'compacted' },
      { kind: 'approval_replay', id: 'a1', tool: 'shell', preview: 'x' },
      { kind: 'run_error', id: 'e1', envelope: { code: 9001, message: 'm', detail: null, traceId: '' } },
    ];
    const out = deriveRenderItems(items);
    expect(out).toHaveLength(3);
    expect(out.every((r) => r.kind === 'single')).toBe(true);
  });
});
