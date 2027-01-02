// useSessionEventTail 判别测试（item 337 B3 活跃期游标续拉）：基线建立 → 游标
// 推进 → notice 轮增量行经 items_merge 补进主流；非活跃/非空闲门控负例；本地
// run 结束沿 rebase 快进（运行窗落库行不重放——与 SSE 实时渲染不重复）。
// 断言纪律与既有 hooks/page 测试一致：mock client 短路、中文注释、真退出码自证。
import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatProvider, useChatState } from '@/state/chat';
import { useSessionEventTail } from '@/api/hooks';
import { ApiClient } from '@/api/client';
import type { EventDto, Page } from '@/api/types';

function ev(ordinal: number, kind: string, role: number | null, text: string | null): EventDto {
  return {
    ordinal: BigInt(ordinal),
    kind,
    role,
    text,
    meta: null,
    inputTokens: null,
    outputTokens: null,
    createdAt: `2027-01-02T00:00:${String(ordinal % 60).padStart(2, '0')}Z`,
  };
}

/** mock client：events 按游标分流（可变 eventsStore 模拟服务端新落库行）。 */
function makeClient() {
  // cursor → 页（nextCursor = 末条 ordinal 字符串；空页回显请求游标——后端语义）
  let pages: Record<string, Page<EventDto>> = {
    '': {
      items: [ev(1, 'message', 1, '调研一下'), ev(2, 'message', 2, '好的。')],
      nextCursor: '2',
    },
    '2': { items: [], nextCursor: '2' },
  };
  const eventUrls: string[] = [];
  const httpFetch = vi.fn(async (path: string) => {
    if (path === '/api/health') return { status: 'ok', capabilities: ['subagent'] };
    const m = /\/api\/sessions\/s-1\/events\?cursor=([^&]*)/.exec(path);
    if (m) {
      const cursor = m[1] ?? '';
      eventUrls.push(decodeURIComponent(cursor));
      return pages[cursor] ?? { items: [], nextCursor: cursor };
    }
    return null;
  });
  return {
    client: { httpFetch } as unknown as ApiClient,
    eventUrls,
    setPages: (next: Record<string, Page<EventDto>>) => {
      pages = next;
    },
  };
}

function renderTail(
  client: ApiClient,
  opts: { enabled?: boolean; activeCount?: number; idle?: boolean; onTick?: () => void } = {},
) {
  let current = {
    enabled: opts.enabled ?? true,
    activeCount: opts.activeCount ?? 1,
    idle: opts.idle ?? true,
    onTick: opts.onTick,
  };
  const rendered = renderHook(
    () => {
      const state = useChatState();
      useSessionEventTail(client, 's-1', {
        enabled: current.enabled,
        activeCount: current.activeCount,
        idle: current.idle,
        onTick: current.onTick,
      });
      return state;
    },
    { wrapper: ChatProvider },
  );
  return {
    rendered,
    rerenderOpts: (next: Partial<typeof current>) => {
      current = { ...current, ...next };
      rendered.rerender();
    },
  };
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe('useSessionEventTail 活跃期游标续拉（item 337 B3）', () => {
  it('续拉生效：基线建立 → 游标推进 → notice 轮增量行补进主流（判别主路径）', async () => {
    const m = makeClient();
    const onTick = vi.fn();
    const { rendered } = renderTail(m.client, { activeCount: 1, idle: true, onTick });
    // 首 tick（600ms kick）：基线全量拉尽（'' → '2' → 空页）——基线不缓存不合并
    await act(async () => {
      await vi.advanceTimersByTimeAsync(700);
    });
    expect(m.eventUrls).toEqual(['', '2']);
    expect(onTick).toHaveBeenCalled();
    expect(rendered.result.current.items).toHaveLength(0);

    // 服务端落库 notice 轮（Queued 臂：通知 user 行 + 确认正文）→ 下个周期续拉
    m.setPages({
      '2': {
        items: [
          ev(3, 'message', 1, '[sub-agent 调查员 (sa-1) completed · run r9] task: 报告全文'),
          ev(4, 'message', 2, '收到，子代理已完成调研。'),
        ],
        nextCursor: '4',
      },
      '4': { items: [], nextCursor: '4' },
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    // 游标推进：本 tick 从 2 拉到 4（空页收尾）
    expect(m.eventUrls).toEqual(['', '2', '2', '4']);
    // 增量行经 replayToItems → items_merge 补进主流（通知行 + 回复行）
    const items = rendered.result.current.items;
    expect(items).toHaveLength(2);
    expect(items[0]?.kind === 'message' && items[0].id).toBe('o-3');
    expect(items[1]?.kind === 'message' && items[1].id).toBe('o-4');
  });

  it('门控负例：非活跃不拉取；活跃后接管；空闲翻转（run 在途）暂停', async () => {
    const m = makeClient();
    const { rerenderOpts } = renderTail(m.client, { activeCount: 0, idle: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(700);
    });
    // 从未活跃 → engaged=false → 零请求
    expect(m.eventUrls).toEqual([]);
    // 活跃计数 0→1（活跃沿）→ 下个 tick 基线建立
    rerenderOpts({ activeCount: 1 });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(m.eventUrls).toEqual(['', '2']);
    // run 在途（idle=false）：暂停拉取
    rerenderOpts({ idle: false });
    const before = m.eventUrls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6000);
    });
    expect(m.eventUrls.length).toBe(before);
  });

  it('rebase 不重不漏：run 结束沿游标快进越过运行窗落库行（与 SSE 实时渲染不重复），其后 notice 行照常合并', async () => {
    const m = makeClient();
    const { rendered, rerenderOpts } = renderTail(m.client, { activeCount: 1, idle: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(700);
    });
    expect(m.eventUrls).toEqual(['', '2']); // 基线：游标=2

    // 本地 run 在途，期间服务端落库运行行（已由主流 SSE 实时渲染——不该重放）
    rerenderOpts({ idle: false });
    m.setPages({
      '': {
        items: [ev(1, 'message', 1, '调研一下'), ev(2, 'message', 2, '好的。')],
        nextCursor: '2',
      },
      '2': {
        items: [
          ev(3, 'run_started', null, null),
          ev(4, 'message', 1, '运行窗用户行（SSE 已渲染）'),
          ev(5, 'run_finished', null, null),
        ],
        nextCursor: '5',
      },
      '5': { items: [], nextCursor: '5' },
    });
    rerenderOpts({ idle: true });
    // run 结束沿首 tick：rebase 从 '' 快进拉尽丢弃（游标=5，不合并任何行）
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(m.eventUrls).toEqual(['', '2', '', '2', '5']);
    expect(rendered.result.current.items).toHaveLength(0);
    // 其后 notice 行照常续拉合并
    m.setPages({
      '': {
        items: [ev(1, 'message', 1, '调研一下'), ev(2, 'message', 2, '好的。')],
        nextCursor: '2',
      },
      '2': {
        items: [
          ev(3, 'run_started', null, null),
          ev(4, 'message', 1, '运行窗用户行（SSE 已渲染）'),
          ev(5, 'run_finished', null, null),
        ],
        nextCursor: '5',
      },
      '5': {
        items: [ev(6, 'message', 1, '[sub-agent 调查员 (sa-1) completed · run r9] task: 报告')],
        nextCursor: '6',
      },
      '6': { items: [], nextCursor: '6' },
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    const items = rendered.result.current.items;
    expect(items).toHaveLength(1);
    expect(items[0]?.kind === 'message' && items[0].id).toBe('o-6');
  });
});
