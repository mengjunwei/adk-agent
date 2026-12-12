// 四色 toast：push/自动消失/ToastHost 四色语义渲染（v2 第六节）。
import { render, screen, act } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ToastHost, clearToasts, toast } from '@/components/toast';

beforeEach(() => {
  vi.useFakeTimers();
  clearToasts();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('toast', () => {
  it('四种语义入队并渲染（四色映射主题变量）', () => {
    act(() => {
      toast.success('已创建');
      toast.error('删除失败');
      toast.warning('请留意');
      toast.info('提示内容');
    });
    render(<ToastHost />);
    expect(screen.getByTestId('toast-success')).toHaveTextContent('已创建');
    expect(screen.getByTestId('toast-error')).toHaveTextContent('删除失败');
    expect(screen.getByTestId('toast-warning')).toHaveTextContent('请留意');
    expect(screen.getByTestId('toast-info')).toHaveTextContent('提示内容');
    const successEl = screen.getByTestId('toast-success');
    // 四色语义映射主题变量（style 内联 border/background/color）
    expect(successEl.style.borderColor).toBe('var(--done)');
    expect(screen.getByTestId('toast-error').style.borderColor).toBe('var(--error)');
    expect(screen.getByTestId('toast-warning').style.borderColor).toBe('var(--warn)');
    expect(screen.getByTestId('toast-info').style.borderColor).toBe('var(--accent)');
  });

  it('TTL 后自动消失', () => {
    act(() => {
      toast.success('已创建');
    });
    render(<ToastHost />);
    expect(screen.getByTestId('toast-success')).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(3000);
    });
    expect(screen.queryByTestId('toast-success')).not.toBeInTheDocument();
  });

  it('clearToasts 立即清空', () => {
    act(() => {
      toast.info('提示');
    });
    act(() => {
      clearToasts();
    });
    render(<ToastHost />);
    expect(screen.queryByTestId('toast-host')).not.toBeInTheDocument();
  });
});
