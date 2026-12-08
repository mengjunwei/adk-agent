import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { TurnNav, type TurnEntry } from '@/components/TurnNav';

const TURNS: TurnEntry[] = [
  { idx: 0, msgId: 'm-1', preview: '第一个问题' },
  { idx: 4, msgId: 'm-2', preview: '第二个问题', time: '2026-01-01T08:30:00Z' },
  { idx: 9, msgId: 'm-3', preview: '第三个问题', time: 'bad-ts' },
];

describe('TurnNav（轮次导航轨道）', () => {
  it('无轮次不渲染', () => {
    const { container } = render(<TurnNav turns={[]} activeMsgId={null} onJump={() => {}} />);
    expect(container.firstChild).toBeNull();
  });

  it('渲染短横线轨道（每轮一条 + 序号预览 title）', () => {
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={() => {}} />);
    const dashes = document.querySelectorAll('.rail-dash');
    expect(dashes.length).toBe(3);
    expect(dashes[0]?.getAttribute('title')).toContain('#1 · 第一个问题');
    expect(dashes[2]?.getAttribute('title')).toContain('#3 · 第三个问题');
    // msg-{origIdx} 锚语义映射：data-turn-idx = items 下标
    expect(dashes[1]?.getAttribute('data-turn-idx')).toBe('4');
  });

  it('title 时间段（审计 P3 #22 对齐参考实现「#N · HH:MM · 预览」）：有效时刻插入 HH:MM，缺席/无效省略', () => {
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={() => {}} />);
    const dashes = document.querySelectorAll('.rail-dash');
    // 本地时区格式化期望（jsdom Date 跟宿主机时区——硬编码 HH:MM 会跨时区翻车）
    const d = new Date('2026-01-01T08:30:00Z');
    const pad = (x: number) => String(x).padStart(2, '0');
    const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    expect(dashes[1]?.getAttribute('title')).toBe(`#2 · ${hhmm} · 第二个问题`);
    // 缺席 time / 无效时刻：回落纯序号+预览（无空时间段）
    expect(dashes[0]?.getAttribute('title')).toBe('#1 · 第一个问题');
    expect(dashes[2]?.getAttribute('title')).toBe('#3 · 第三个问题');
  });

  it('点击短横线跳转对应轮次（msgId 寻址）', async () => {
    const onJump = vi.fn();
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={onJump} />);
    const second = document.querySelectorAll('.rail-dash')[1];
    if (!second) throw new Error('短横线轨道未渲染');
    await userEvent.click(second);
    expect(onJump).toHaveBeenCalledWith('m-2');
  });

  it('顶/底箭头跳转首末轮', async () => {
    const onJump = vi.fn();
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={onJump} />);
    await userEvent.click(screen.getByTitle('跳转至会话开头'));
    expect(onJump).toHaveBeenLastCalledWith('m-1');
    await userEvent.click(screen.getByTitle('跳转至会话结尾'));
    expect(onJump).toHaveBeenLastCalledWith('m-3');
  });

  it('当前轮高亮（active 短横线 + 悬停浮层 active 项）', async () => {
    const onJump = vi.fn();
    render(<TurnNav turns={TURNS} activeMsgId="m-2" onJump={onJump} />);
    const active = document.querySelector('.rail-dash.active');
    expect(active?.getAttribute('data-turn-idx')).toBe('4');
    // 悬停展开浮层（React onMouseEnter 由 mouseover 派生）：全部轮次预览 + 当前轮蓝色高亮
    fireEvent.mouseOver(screen.getByTestId('turn-nav'));
    const flyout = await screen.findByTestId('turn-flyout');
    const activeItem = flyout.querySelector('.rail-flyout-item.active');
    expect(activeItem?.querySelector('.flyout-text')?.textContent).toBe('第二个问题');
    expect(activeItem?.querySelector('.flyout-dash.active')).not.toBeNull();
    // 点击浮层项跳转
    await userEvent.click(activeItem as HTMLElement);
    expect(onJump).toHaveBeenCalledWith('m-2');
  });
});
