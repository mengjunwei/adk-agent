import { act, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RollingText } from '@/components/RollingText';

// 节拍常量同源校验（参照 i2e：停留 800ms / 排队超时 250ms / 队列 2）
const HOLD = 800;

function html() {
  return document.body.innerHTML;
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

function rerenderKey(view: ReturnType<typeof render>, key: string, text: string) {
  act(() => {
    view.rerender(
      <RollingText contentKey={key} contentRefreshVersion={text}>
        <span>{text}</span>
      </RollingText>,
    );
  });
}

describe('RollingText（参照 ST/i2e 竖向滚动切换）', () => {
  it('首条不播入场动画；同键仅刷新版本变化 → 原地更新、不出退出位', () => {
    const view = render(
      <RollingText contentKey="a" contentRefreshVersion="1">
        <span>一</span>
      </RollingText>,
    );
    const root = screen.getByTestId('rolling-text');
    expect(root.querySelector('.roll-in')).toBeNull();
    expect(root).toHaveTextContent('一');
    // 流式增量：同键文本增长
    rerenderKey(view, 'a', '一行半');
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('一行半');
    expect(screen.getByTestId('rolling-text').querySelector('.roll-out')).toBeNull();
    expect(screen.getByTestId('rolling-text').dataset['rolling']).toBeUndefined();
  });

  it('内容键变化：旧内容进退出位（roll-out + aria-hidden）、新内容入场（roll-in）', () => {
    const view = render(
      <RollingText contentKey="a">
        <span>旧</span>
      </RollingText>,
    );
    rerenderKey(view, 'b', '新');
    const root = screen.getByTestId('rolling-text');
    expect(root.dataset['rolling']).toBe('true');
    const out = root.querySelector('.roll-out');
    const inn = root.querySelector('.roll-in');
    expect(out).not.toBeNull();
    expect(out).toHaveTextContent('旧');
    expect(out).toHaveAttribute('aria-hidden', 'true');
    expect(inn).toHaveTextContent('新');
    // 停留期结束且无排队：退出位收账
    act(() => {
      vi.advanceTimersByTime(HOLD);
    });
    expect(screen.getByTestId('rolling-text').querySelector('.roll-out')).toBeNull();
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('新');
  });

  it('最短停留 800ms：停留期内到达的新键先入队，到点才顶替', () => {
    const view = render(
      <RollingText contentKey="a">
        <span>A</span>
      </RollingText>,
    );
    rerenderKey(view, 'b', 'B');
    act(() => {
      vi.advanceTimersByTime(HOLD - 100);
    });
    rerenderKey(view, 'c', 'C');
    // 仍在 B 的停留期：C 未顶替
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('B');
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('C');
  });

  it('排队超时（>250ms）且队列多条 → 只保留最新一条（中间条不补播）', () => {
    // 场景：定时器被冻结期间（主线程卡顿 / 假时钟一次推进）连到 B、C、D
    const view = render(
      <RollingText contentKey="a">
        <span>A</span>
      </RollingText>,
    );
    rerenderKey(view, 'b', 'B');
    rerenderKey(view, 'c', 'C');
    // 队列 = [B, C]（上限 2）；停留期远超 250ms 后才到点
    act(() => {
      vi.advanceTimersByTime(HOLD + 500);
    });
    // 超时 + 多条 → 直接推进到最新（C）
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('C');
  });

  it('队列同键条目原地替换（最新快照）', () => {
    const view = render(
      <RollingText contentKey="a">
        <span>A</span>
      </RollingText>,
    );
    rerenderKey(view, 'b', 'B');
    act(() => {
      vi.advanceTimersByTime(HOLD - 50);
    });
    rerenderKey(view, 'c', 'C-1');
    rerenderKey(view, 'c', 'C-2');
    act(() => {
      vi.advanceTimersByTime(50);
    });
    expect(screen.getByTestId('rolling-text')).toHaveTextContent('C-2');
    expect(html()).not.toContain('C-1');
  });

  it('enabled=false → 纯静态渲染（无滚动容器）；尾随内容不参与滚动', () => {
    const { container } = render(
      <RollingText contentKey="a" enabled={false} trailing={<b>尾</b>}>
        <span>静态</span>
      </RollingText>,
    );
    expect(screen.queryByTestId('rolling-text')).toBeNull();
    expect(container).toHaveTextContent('静态尾');
    const view = render(
      <RollingText contentKey="a" trailing={<b>尾</b>}>
        <span>正文</span>
      </RollingText>,
    );
    const root = screen.getByTestId('rolling-text');
    expect(root.querySelector('b')).toHaveTextContent('尾');
    expect(root.querySelector('b')?.classList.contains('roll-in')).toBe(false);
    view.unmount();
  });

  it('prefers-reduced-motion → 静态渲染', () => {
    const original = window.matchMedia;
    window.matchMedia = ((q: string) => ({
      matches: q.includes('prefers-reduced-motion'),
      media: q,
      addEventListener: () => {},
      removeEventListener: () => {},
    })) as unknown as typeof window.matchMedia;
    try {
      render(
        <RollingText contentKey="a">
          <span>减弱</span>
        </RollingText>,
      );
      expect(screen.queryByTestId('rolling-text')).toBeNull();
    } finally {
      window.matchMedia = original;
    }
  });
});
