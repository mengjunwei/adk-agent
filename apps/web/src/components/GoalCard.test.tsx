// goal 胶囊 + 详情面板测试（用户裁定：底部通栏撤除，胶囊化对齐参照实现）：
// 胶囊主视图（状态点/摘要/默认收起）、面板显隐（悬停延迟/点击钉住/Esc）、
// 面板四要素（五态徽标/目标全文/已用时长/预算进度）与四操作（暂停/恢复/
// 标记完成/清除）+ reducer 未知 SSE type 忽略约定回归（brief 三测试）。
// 断言纪律与既有组件测试一致：中文文案、role 寻址、中文注释。
import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { GoalCard } from '@/components/GoalCard';
import { applySseEvent, initialChatState } from '@/state/chat';
import type { GoalSnapshot, SseEvent } from '@/api/types';

/** GoalSnapshot 夹具（ts-rs 生成物：tokensUsed/tokenBudget 类型标注 bigint——
 * JSON 运行时实为 number，测试传 bigint 字面量锁类型口径，与 wire 生成物一致）。 */
function snap(overrides: Partial<GoalSnapshot>): GoalSnapshot {
  return {
    goalId: 'g-1',
    sessionId: 's-1',
    objective: '整理仓库依赖',
    status: 'active',
    pauseReason: null,
    tokenBudget: 1000n,
    tokensUsed: 300n,
    runSeq: 1n,
    consecutiveEmptyRuns: 0,
    timeUsedSeconds: 0n,
    createdAt: '2026-12-06T00:00:00Z',
    updatedAt: '2026-12-06T00:00:00Z',
    ...overrides,
  };
}

/** 开面板 helper（点击钉住路径）：主视图默认收起，面板内要素/操作断言均先经
 * 此展开。用 click 而非 hover——钉住态稳定（不依赖合成 mouseleave 序列，
 * fireEvent.mouseLeave 裸事件不触发 React onMouseLeave——需 userEvent 完整
 * pointer 序列，见显隐专用用例）。 */
function openPanel() {
  fireEvent.click(screen.getByTestId('goal-capsule'));
}

describe('GoalCard 胶囊主视图', () => {
  it('capsule_collapsed_by_default：胶囊渲染状态点+摘要，面板不渲染', () => {
    render(<GoalCard goal={snap({ objective: '整理仓库依赖并升级补丁版本' })} busy={false} />);
    const capsule = screen.getByTestId('goal-capsule');
    expect(capsule).toHaveAttribute('aria-expanded', 'false');
    // 摘要单行截断呈现 + title 悬浮全文（胶囊侧轻量在场感）
    expect(screen.getByTestId('goal-capsule-summary')).toHaveTextContent('整理仓库依赖并升级补丁版本');
    expect(capsule).toHaveAttribute('title', '整理仓库依赖并升级补丁版本');
    expect(screen.getByTestId('goal-status-dot')).toBeInTheDocument();
    // 通栏时代全要素（全文/时长/操作钮）收进面板——收起态一律缺席
    expect(screen.queryByTestId('goal-panel')).not.toBeInTheDocument();
    expect(screen.queryByTestId('goal-objective')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '暂停' })).not.toBeInTheDocument();
  });

  it('hover_show_delayed_hide：悬停显面板，离开 150ms 延迟关，面板内悬停保持', () => {
    vi.useFakeTimers();
    try {
      render(<GoalCard goal={snap({})} busy={false} />);
      const capsule = screen.getByTestId('goal-capsule');
      // React 合成 mouseEnter/mouseLeave 由 mouseover/mouseout 派生
      //（testing-library 惯例——裸 mouseenter/mouseleave 事件不触发）
      fireEvent.mouseOver(capsule);
      expect(screen.getByTestId('goal-panel')).toBeInTheDocument();
      // 离开胶囊但 150ms 内面板内悬停 → 保持（防间隙闪烁）
      fireEvent.mouseOut(capsule, { relatedTarget: document.body });
      fireEvent.mouseOver(screen.getByTestId('goal-panel'));
      act(() => vi.advanceTimersByTime(300));
      expect(screen.getByTestId('goal-panel')).toBeInTheDocument();
      // 面板离开 + 150ms 到点 → 关（act 包裹：act 环境外 setState 被排队
      // 不渲染——React 18 行为，时间推进须入 act 才 flush 卸载）
      fireEvent.mouseOut(screen.getByTestId('goal-panel'), { relatedTarget: document.body });
      act(() => vi.advanceTimersByTime(300));
      expect(screen.queryByTestId('goal-panel')).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers(); // 假时钟泄漏会级联卡死后续 userEvent 用例
    }
  });

  it('click_pins_panel：点击钉住（移开不关），Esc 关闭', () => {
    vi.useFakeTimers();
    try {
      render(<GoalCard goal={snap({})} busy={false} />);
      const capsule = screen.getByTestId('goal-capsule');
      fireEvent.click(capsule);
      expect(capsule).toHaveAttribute('aria-expanded', 'true');
      expect(screen.getByTestId('goal-panel')).toBeInTheDocument();
      // 钉住态：悬停离开不隐（触屏/键盘路径的唯一关闭是再点/Esc）
      fireEvent.mouseOut(capsule, { relatedTarget: document.body });
      act(() => vi.advanceTimersByTime(500));
      expect(screen.getByTestId('goal-panel')).toBeInTheDocument();
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(screen.queryByTestId('goal-panel')).not.toBeInTheDocument();
      expect(capsule).toHaveAttribute('aria-expanded', 'false');
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('GoalCard 面板要素', () => {
  it('renders_active_state_with_budget_progress：active + 预算 → 徽标与进度渲染', () => {
    render(
      <GoalCard
        goal={snap({ status: 'active', tokenBudget: 1000n, tokensUsed: 300n })}
        busy={false}
        onResume={vi.fn()}
      />,
    );
    openPanel();
    // 五态徽标（active=进行中）与预算进度（30%）渲染
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('进行中');
    const bar = screen.getByRole('progressbar');
    expect(bar).toBeInTheDocument();
    expect(bar).toHaveAttribute('aria-valuenow', '30');
  });

  it('objective 目标全文渲染（面板内 wrap 不截断）', () => {
    render(<GoalCard goal={snap({ objective: '整理仓库依赖并升级补丁版本' })} busy={false} />);
    openPanel();
    expect(screen.getByTestId('goal-objective')).toHaveTextContent('整理仓库依赖并升级补丁版本');
  });

  it('已用时长显示（createdAt 起算——2h 前创建显示 2h 0m）', () => {
    const createdAt = new Date(Date.now() - 2 * 3_600_000).toISOString();
    render(<GoalCard goal={snap({ createdAt })} busy={false} />);
    openPanel();
    expect(screen.getByTestId('goal-elapsed')).toHaveTextContent(/2h 0m/);
  });

  it('活跃时长精确计量（后端联动批 2）：timeUsedSeconds 优先于 createdAt 近似', () => {
    // 服务端活跃段累计 45m（暂停结账产物）——不再从 createdAt（旧口径会显 2h+）
    // 起算；paused 态时长冻结（无在途段补算）
    const createdAt = new Date(Date.now() - 2 * 3_600_000).toISOString();
    render(
      <GoalCard
        goal={snap({ createdAt, status: 'paused', timeUsedSeconds: 2700n })}
        busy={false}
      />,
    );
    openPanel();
    expect(screen.getByTestId('goal-elapsed')).toHaveTextContent(/45m/);
    expect(screen.getByTestId('goal-elapsed')).not.toHaveTextContent(/2h/);
  });

  it('活跃时长精确计量：active 态在途段按 updatedAt 增量本地补算', () => {
    // 服务端快照 30m（updated_at 10 分钟前）——active 在途段补算 ≈ 40m（±时钟
    // 抖动放 35m 下限），且远大于快照值（补算生效）
    const updatedAt = new Date(Date.now() - 600_000).toISOString();
    render(<GoalCard goal={snap({ status: 'active', timeUsedSeconds: 1800n, updatedAt })} busy={false} />);
    openPanel();
    const text = screen.getByTestId('goal-elapsed').textContent ?? '';
    expect(text).toMatch(/40m|39m/);
  });
});

describe('GoalCard 面板操作（单态主钮 + 次要/danger 分区）', () => {
  it('active 态主钮：暂停钮点击回调 onPatch("paused")；恢复/完成确认缺席', async () => {
    const onPatch = vi.fn();
    render(<GoalCard goal={snap({ status: 'active' })} busy={false} onPatch={onPatch} />);
    openPanel();
    await userEvent.click(screen.getByRole('button', { name: '暂停' }));
    expect(onPatch).toHaveBeenCalledWith('paused');
    // 单态主钮纪律：active 态不显恢复执行（绝不三钮并列）
    expect(screen.queryByRole('button', { name: '恢复执行' })).not.toBeInTheDocument();
  });

  it('paused_shows_reason_and_resume_button：paused → 提示条 + 恢复主钮；complete → 钮不可见', async () => {
    const onResume = vi.fn();
    const { rerender } = render(
      <GoalCard
        goal={snap({
          status: 'paused',
          pauseReason: '无人值守轮等待审批：整理仓库依赖',
        })}
        busy={false}
        onResume={onResume}
      />,
    );
    openPanel();
    // pause_reason 提示条可见，恢复主钮可见且点击回调；active 态暂停钮缺席（单态）
    expect(screen.getByText(/无人值守轮等待审批/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '暂停' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '恢复执行' }));
    expect(onResume).toHaveBeenCalledTimes(1);
    // complete 终态：恢复按钮不可见（仅 paused/budget_limited 可恢复）
    rerender(
      <GoalCard
        goal={snap({ status: 'complete', pauseReason: null })}
        busy={false}
        onResume={onResume}
      />,
    );
    expect(screen.queryByRole('button', { name: '恢复执行' })).toBeNull();
  });

  it('标记完成行内二次确认：首点进确认态，再点回调 onPatch("complete")', async () => {
    const onPatch = vi.fn();
    render(<GoalCard goal={snap({ status: 'active' })} busy={false} onPatch={onPatch} />);
    openPanel();
    await userEvent.click(screen.getByRole('button', { name: '标记完成' }));
    // 确认态（complete 冻结不可逆——二次确认防误触），未回调
    expect(onPatch).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: '确认完成' }));
    expect(onPatch).toHaveBeenCalledWith('complete');
  });

  it('清除目标（后端联动批 3）：danger 位清除钮 → 行内确认 → 确认回调 onClear', async () => {
    const onClear = vi.fn();
    render(<GoalCard goal={snap({})} busy={false} onClear={onClear} />);
    openPanel();
    // 首点进确认态（危险动作二次确认——goal 行删除 + 在途轮取消不可逆）
    await userEvent.click(screen.getByTestId('goal-clear'));
    expect(screen.getByTestId('goal-clear-confirm')).toHaveTextContent('清除目标及在途轮？');
    await userEvent.click(screen.getByTestId('goal-confirm-clear'));
    expect(onClear).toHaveBeenCalledTimes(1);
    // 确认后退出确认态
    expect(screen.queryByTestId('goal-clear-confirm')).not.toBeInTheDocument();
  });

  it('清除取消路径：确认态点取消不触发回调', async () => {
    const onClear = vi.fn();
    render(<GoalCard goal={snap({})} busy={false} onClear={onClear} />);
    openPanel();
    await userEvent.click(screen.getByTestId('goal-clear'));
    await userEvent.click(screen.getByRole('button', { name: '取消' }));
    expect(onClear).not.toHaveBeenCalled();
  });

  it('complete 终态：主钮/标记完成均不渲染（CASE ① 冻结），清除保持可达', () => {
    render(<GoalCard goal={snap({ status: 'complete' })} busy={false} onPatch={vi.fn()} />);
    openPanel();
    expect(screen.queryByRole('button', { name: '暂停' })).toBeNull();
    expect(screen.queryByRole('button', { name: '标记完成' })).toBeNull();
    expect(screen.queryByRole('button', { name: '确认完成' })).toBeNull();
    // 终态在场文案 + 清除（显式换目标通道）
    expect(screen.getByText('目标已完成')).toBeInTheDocument();
    expect(screen.getByTestId('goal-clear')).toBeInTheDocument();
  });

  it('paused 态：标记完成仍可达（终态化出口），恢复主钮并存（分区非平铺）', () => {
    render(<GoalCard goal={snap({ status: 'paused' })} busy={false} onPatch={vi.fn()} onResume={vi.fn()} />);
    openPanel();
    expect(screen.getByRole('button', { name: '标记完成' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '恢复执行' })).toBeInTheDocument();
  });

  it('ask 挂起对齐（追加批 C）：waitingAsk + paused → 等待回答徽标，恢复钮不出现', () => {
    render(
      <GoalCard
        goal={snap({ status: 'paused', pauseReason: '无人值守轮等待审批：目标' })}
        busy={false}
        onResume={vi.fn()}
        waitingAsk
      />,
    );
    openPanel();
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('等待回答');
    expect(screen.queryByRole('button', { name: '恢复执行' })).not.toBeInTheDocument();
    // pause_reason 提示条保留（触发语境可见）
    expect(screen.getByText(/无人值守轮等待审批/)).toBeInTheDocument();
  });

  it('ask 挂起对齐：waitingAsk 仅 paused 生效（active 态不受影响），exec 挂起不算', () => {
    const { rerender } = render(
      <GoalCard goal={snap({ status: 'active' })} busy={false} waitingAsk />,
    );
    openPanel();
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('进行中');
    rerender(
      <GoalCard goal={snap({ status: 'paused' })} busy={false} waitingAsk={false} />,
    );
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('已暂停');
    expect(screen.getByRole('button', { name: '恢复执行' })).toBeInTheDocument();
  });

  it('panel_height_clamp（评审 M-5 顺手修）：面板容器钳 60vh + 纵向滚动，超长 objective 不溢出视口', () => {
    render(<GoalCard goal={snap({ objective: '超'.repeat(2000) })} busy={false} />);
    openPanel();
    const panel = screen.getByTestId('goal-panel');
    const box = panel.firstElementChild;
    expect(box).not.toBeNull();
    // max-h-[60vh] overflow-auto（jsdom 无布局引擎——锁类名契约即锁视觉钳制）
    expect(box?.className).toContain('max-h-[60vh]');
    expect(box?.className).toContain('overflow-auto');
  });
});

describe('GoalCard reducer 约定回归', () => {
  it('unknown_sse_type_ignored：reducer 收到未知 type 不抛错不渲染（既有约定回归断言）', () => {
    // wire SseEvent 未标 non_exhaustive，协议前向兼容依赖 reducer default 静默忽略
    const s = applySseEvent(initialChatState, {
      type: 'future_event',
      payload: 1,
    } as unknown as SseEvent);
    expect(s).toBe(initialChatState); // default 分支同引用返回（不变性）
    expect(s.items.length).toBe(0);
  });
});
