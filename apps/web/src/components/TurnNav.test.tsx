import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { TurnNav, type TurnEntry } from '@/components/TurnNav';

const TURNS: TurnEntry[] = [
  { idx: 0, msgId: 'm-1', preview: '第一个问题', answer: '第一轮回答' },
  { idx: 4, msgId: 'm-2', preview: '第二个问题', time: '2026-01-01T08:30:00Z' },
  { idx: 9, msgId: 'm-3', preview: '第三个问题', time: 'bad-ts' },
];

const dash = (i: number) => document.querySelectorAll('.rail-dash')[i] as HTMLElement;

describe('TurnNav（轮次导航——参照实现 jAn/MAn 极简刻度条）', () => {
  it('无轮次不渲染；单轮保留占位但不出刻度（参照 p.length<2）', () => {
    const { container } = render(<TurnNav turns={[]} activeMsgId={null} onJump={() => {}} />);
    expect(container.firstChild).toBeNull();
    render(<TurnNav turns={TURNS.slice(0, 1)} activeMsgId={null} onJump={() => {}} />);
    expect(screen.getByTestId('turn-nav')).toBeInTheDocument();
    expect(document.querySelectorAll('.rail-dash')).toHaveLength(0);
  });

  it('一轮一枚刻度（无箭头 / 无轨道按钮）；序号 + 时刻 + 预览进无障碍标签与 title', () => {
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={() => {}} />);
    expect(document.querySelectorAll('.rail-dash')).toHaveLength(3);
    expect(screen.queryByTitle('跳转至会话开头')).toBeNull();
    expect(screen.queryByTitle('跳转至会话结尾')).toBeNull();
    expect(dash(0).getAttribute('aria-label')).toBe('跳转到第 1 个问题');
    // msg-{origIdx} 锚语义映射：data-turn-idx = items 下标
    expect(dash(1).getAttribute('data-turn-idx')).toBe('4');
  });

  it('title 时间段（审计 P3 #22 对齐参考实现「#N · HH:MM · 预览」）：有效时刻插入 HH:MM，缺席/无效省略', () => {
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={() => {}} />);
    // 本地时区格式化期望（jsdom Date 跟宿主机时区——硬编码 HH:MM 会跨时区翻车）
    const d = new Date('2026-01-01T08:30:00Z');
    const pad = (x: number) => String(x).padStart(2, '0');
    const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    expect(dash(1).getAttribute('title')).toBe(`#2 · ${hhmm} · 第二个问题`);
    // 缺席 time / 无效时刻：回落纯序号+预览（无空时间段）
    expect(dash(0).getAttribute('title')).toBe('#1 · 第一个问题');
    expect(dash(2).getAttribute('title')).toBe('#3 · 第三个问题');
  });

  it('点击刻度跳转对应轮次（msgId 寻址）', async () => {
    const onJump = vi.fn();
    render(<TurnNav turns={TURNS} activeMsgId={null} onJump={onJump} />);
    await userEvent.click(dash(1));
    expect(onJump).toHaveBeenCalledWith('m-2');
  });

  it('激活轮实色（active）、其余静息（idle）', () => {
    render(<TurnNav turns={TURNS} activeMsgId="m-2" onJump={() => {}} />);
    expect(dash(1).getAttribute('data-tone')).toBe('active');
    expect(dash(1).getAttribute('aria-current')).toBe('location');
    expect(dash(0).getAttribute('data-tone')).toBe('idle');
    expect(dash(2).getAttribute('data-tone')).toBe('idle');
  });

  it('悬停某枚刻度：相邻刻度按距离取峰 / 近 / 中（参照 ryt），右侧浮出该轮预览卡', () => {
    const onJump = vi.fn();
    render(<TurnNav turns={TURNS} activeMsgId="m-3" onJump={onJump} />);
    fireEvent.pointerEnter(dash(1));
    expect(dash(1).getAttribute('data-tone')).toBe('peak');
    expect(dash(0).getAttribute('data-tone')).toBe('near');
    expect(dash(2).getAttribute('data-tone')).toBe('near');
    const card = screen.getByTestId('turn-card');
    expect(card.querySelector('.rail-card-q')?.textContent).toBe('第二个问题');
    // 无回答预览不出副文
    expect(card.querySelector('.rail-card-a')).toBeNull();
    // 悬首枚：峰 / 近 / 中 三档齐
    fireEvent.pointerEnter(dash(0));
    expect(dash(0).getAttribute('data-tone')).toBe('peak');
    expect(dash(1).getAttribute('data-tone')).toBe('near');
    expect(screen.getByTestId('turn-card').querySelector('.rail-card-a')?.textContent).toBe(
      '第一轮回答',
    );
    fireEvent.pointerLeave(screen.getByTestId('turn-nav'));
    expect(screen.queryByTestId('turn-card')).toBeNull();
    // 离开后回到激活态
    expect(dash(2).getAttribute('data-tone')).toBe('active');
  });

  it('在途轮标记 running（静息不透明度抬升由 CSS 承担）', () => {
    render(
      <TurnNav
        turns={[
          ...TURNS.slice(0, 2),
          { idx: 9, msgId: 'm-3', preview: '第三个问题', running: true },
        ]}
        activeMsgId={null}
        onJump={() => {}}
      />,
    );
    expect(dash(2).getAttribute('data-running')).toBe('true');
    expect(dash(0).getAttribute('data-running')).toBe('false');
  });
});
