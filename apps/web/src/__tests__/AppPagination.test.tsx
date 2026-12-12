// 统一分页器三约定（v2 第四节）：恒渲染 / pageSizes 固定 / pageSize 变更回第 1 页。
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { AppPagination } from '@/components/AppPagination';

function setup(total: number, onPageChange = vi.fn(), page = 1, pageSize = 10): ReturnType<typeof vi.fn> {
  render(<AppPagination page={page} pageSize={pageSize} total={total} onPageChange={onPageChange} />);
  return onPageChange;
}

describe('AppPagination 三约定', () => {
  it('约定① 恒渲染：total=0 空数据也显示（底部靠右，不做条件隐藏）', () => {
    setup(0);
    expect(screen.getByTestId('app-pagination')).toBeInTheDocument();
    // 共 0 条 + sizes/翻页控件全部在位
    expect(screen.getByLabelText('每页条数')).toBeInTheDocument();
    expect(screen.getByLabelText('跳转页码')).toBeInTheDocument();
    expect(screen.getByLabelText('上一页')).toBeDisabled();
    expect(screen.getByLabelText('下一页')).toBeDisabled();
  });

  it('约定② pageSizes 固定 [10, 20, 50, 100]', () => {
    setup(0);
    const sizes = Array.from(screen.getByLabelText('每页条数').querySelectorAll('option')).map(
      (o) => o.value,
    );
    expect(sizes).toEqual(['10', '20', '50', '100']);
  });

  it('约定③ pageSize 变更自动回第 1 页', async () => {
    const onPageChange = setup(250, vi.fn(), 3, 10);
    await userEvent.selectOptions(screen.getByLabelText('每页条数'), '50');
    expect(onPageChange).toHaveBeenCalledWith(1, 50);
  });

  it('翻页：上一页/下一页/页码点击回调（边界禁用）', async () => {
    const onPageChange = setup(35, vi.fn(), 2, 10);
    await userEvent.click(screen.getByLabelText('下一页'));
    expect(onPageChange).toHaveBeenLastCalledWith(3, 10);
    await userEvent.click(screen.getByLabelText('上一页'));
    expect(onPageChange).toHaveBeenLastCalledWith(1, 10);
    // 第 2/4 页页码钮
    await userEvent.click(screen.getByLabelText('第 4 页'));
    expect(onPageChange).toHaveBeenLastCalledWith(4, 10);
    // 边界：当前第 2 页「上一页」可达、「第 1 页」按钮高亮当前页
    expect(screen.getByLabelText('第 1 页').getAttribute('aria-current')).toBe(null);
    expect(screen.getByLabelText('第 2 页').getAttribute('aria-current')).toBe('page');
  });

  it('jumper 跳页（Enter 提交，越界收敛到总页数）', async () => {
    const onPageChange = setup(35, vi.fn(), 1, 10);
    const jumper = screen.getByLabelText('跳转页码');
    await userEvent.type(jumper, '3{enter}');
    expect(onPageChange).toHaveBeenLastCalledWith(3, 10);
    await userEvent.type(screen.getByLabelText('跳转页码'), '99{enter}');
    expect(onPageChange).toHaveBeenLastCalledWith(4, 10);
  });
});
