import { useEffect, useRef } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { UiItem } from '@/state/chat';
import { MessageBubble } from '@/components/MessageBubble';

function Row(props: { item: UiItem }) {
  const { item } = props;
  if (item.kind === 'message') return <MessageBubble item={item} />;
  if (item.kind === 'tool') {
    return (
      <div className="my-2 rounded-lg border border-slate-200 bg-slate-50 px-4 py-2 text-sm text-slate-600">
        工具 {item.tool}（{item.status}）
      </div>
    );
  }
  return (
    <div className="my-2 rounded-lg border border-red-200 bg-red-50 px-4 py-2 text-sm text-red-700">
      出错了：{item.envelope.message}（码 {item.envelope.code}）
    </div>
  );
}

export function MessageList(props: { items: UiItem[] }) {
  const parentRef = useRef<HTMLDivElement>(null);
  // react-hooks v7 将 @tanstack/react-virtual 列入已知不兼容库清单（保守规则、无版本判定）；
  // virtual-core 3.19 起虚拟项已是 stable lazy view，此处按 brief 钦定库使用，禁用该警告
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: props.items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 96,
    overscan: 10,
    initialRect: { width: 800, height: 600 }, // jsdom/SSR 下 scrollElement 未量测时的初始视口
  });
  const lastIndex = props.items.length - 1;
  useEffect(() => {
    if (lastIndex >= 0) virtualizer.scrollToIndex(lastIndex);
  }, [lastIndex, virtualizer]);
  return (
    <div
      ref={parentRef}
      className="flex-1 overflow-y-auto bg-canvas px-4"
      data-testid="message-list"
    >
      <div
        style={{ height: `${virtualizer.getTotalSize()}px`, position: 'relative', width: '100%' }}
      >
        {virtualizer.getVirtualItems().map((vi) => {
          const item = props.items[vi.index];
          if (!item) return null;
          return (
            <div
              key={vi.key}
              data-index={vi.index}
              ref={virtualizer.measureElement}
              style={{
                position: 'absolute',
                top: 0,
                left: 0,
                width: '100%',
                transform: `translateY(${vi.start}px)`,
              }}
            >
              <Row item={item} />
            </div>
          );
        })}
      </div>
    </div>
  );
}
