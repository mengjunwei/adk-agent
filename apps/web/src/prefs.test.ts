// 「显示思考过程」偏好 store：设置即持久化并通知订阅者 / 跨标签页 storage 同步。
import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { showReasoningEnabled, useShowReasoning } from '@/prefs';

const KEY = 'adk.showReasoning';

function storageSync(): void {
  window.dispatchEvent(new StorageEvent('storage', { key: KEY }));
}

/** 复位为「开」（模块级 store 跨用例存活——经设置通道复位，存储键清回缺席=默认）。 */
afterEach(() => {
  const { result } = renderHook(() => useShowReasoning());
  act(() => result.current[1](true));
  localStorage.removeItem(KEY);
  expect(showReasoningEnabled()).toBe(true);
});

describe('prefs 显示思考过程', () => {
  it('缺省开；设置即持久化并通知订阅者（已挂载的 hook 即时取到新值）', () => {
    const { result } = renderHook(() => useShowReasoning());
    expect(result.current[0]).toBe(true);
    act(() => result.current[1](false));
    expect(result.current[0]).toBe(false);
    expect(localStorage.getItem(KEY)).toBe('0');
    act(() => result.current[1](true));
    expect(result.current[0]).toBe(true);
    expect(localStorage.getItem(KEY)).toBe('1');
  });

  it('同值设置不写存储', () => {
    const { result } = renderHook(() => useShowReasoning());
    const setItem = vi.spyOn(Storage.prototype, 'setItem');
    act(() => result.current[1](result.current[0]));
    expect(setItem).not.toHaveBeenCalled();
    setItem.mockRestore();
  });

  it('跨标签页：storage 事件同步（另一标签页改了 localStorage）', () => {
    const { result } = renderHook(() => useShowReasoning());
    expect(result.current[0]).toBe(true);
    localStorage.setItem(KEY, '0');
    act(storageSync);
    expect(result.current[0]).toBe(false);
    // 非本键的 storage 事件不扰动取值
    localStorage.setItem(KEY, '1');
    act(() => window.dispatchEvent(new StorageEvent('storage', { key: 'adk.theme' })));
    expect(result.current[0]).toBe(false);
  });
});
