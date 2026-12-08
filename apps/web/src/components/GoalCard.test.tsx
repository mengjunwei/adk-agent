// goal 状态卡最小 UI 测试（Task 10）：五态徽标/预算进度/暂停原因/恢复按钮
// 四要素渲染 + reducer 未知 SSE type 忽略约定回归（brief 三测试）。
// 断言纪律与既有组件测试一致：中文文案、role 寻址、中文注释。
import { render, screen } from '@testing-library/react';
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

describe('GoalCard', () => {
  it('renders_active_state_with_budget_progress：active + 预算 → 徽标与进度渲染', () => {
    render(
      <GoalCard
        goal={snap({ status: 'active', tokenBudget: 1000n, tokensUsed: 300n })}
        busy={false}
        onResume={vi.fn()}
      />,
    );
    // 五态徽标（active=进行中）与预算进度（30%）渲染
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('进行中');
    const bar = screen.getByRole('progressbar');
    expect(bar).toBeInTheDocument();
    expect(bar).toHaveAttribute('aria-valuenow', '30');
  });

  it('paused_shows_reason_and_resume_button：paused → 提示条 + 恢复按钮可见；complete → 按钮不可见', async () => {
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
    // pause_reason 提示条可见，恢复按钮可见且点击回调
    expect(screen.getByText(/无人值守轮等待审批/)).toBeInTheDocument();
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

describe('GoalCard 目标文本/时长/操作钮（审计 P2）', () => {
  it('objective 目标文本渲染（title 悬浮全文）', () => {
    render(
      <GoalCard goal={snap({ objective: '整理仓库依赖并升级补丁版本' })} busy={false} />,
    );
    const obj = screen.getByTestId('goal-objective');
    expect(obj).toHaveTextContent('整理仓库依赖并升级补丁版本');
    expect(obj).toHaveAttribute('title', '整理仓库依赖并升级补丁版本');
  });

  it('已用时长显示（createdAt 起算——2h 前创建显示 2h 0m）', () => {
    const createdAt = new Date(Date.now() - 2 * 3_600_000).toISOString();
    render(<GoalCard goal={snap({ createdAt })} busy={false} />);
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
    expect(screen.getByTestId('goal-elapsed')).toHaveTextContent(/45m/);
    expect(screen.getByTestId('goal-elapsed')).not.toHaveTextContent(/2h/);
  });

  it('活跃时长精确计量：active 态在途段按 updatedAt 增量本地补算', () => {
    // 服务端快照 30m（updated_at 10 分钟前）——active 在途段补算 ≈ 40m（±时钟
    // 抖动放 35m 下限），且远大于快照值（补算生效）
    const updatedAt = new Date(Date.now() - 600_000).toISOString();
    render(
      <GoalCard goal={snap({ status: 'active', timeUsedSeconds: 1800n, updatedAt })} busy={false} />,
    );
    const text = screen.getByTestId('goal-elapsed').textContent ?? '';
    expect(text).toMatch(/40m|39m/);
  });

  it('active 态操作钮组：暂停钮点击回调 onPatch("paused")', async () => {
    const onPatch = vi.fn();
    render(<GoalCard goal={snap({ status: 'active' })} busy={false} onPatch={onPatch} />);
    await userEvent.click(screen.getByRole('button', { name: '暂停' }));
    expect(onPatch).toHaveBeenCalledWith('paused');
  });

  it('标记完成行内二次确认：首点进确认态，再点回调 onPatch("complete")', async () => {
    const onPatch = vi.fn();
    render(<GoalCard goal={snap({ status: 'active' })} busy={false} onPatch={onPatch} />);
    await userEvent.click(screen.getByRole('button', { name: '标记完成' }));
    // 确认态（complete 冻结不可逆——二次确认防误触），未回调
    expect(onPatch).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: '确认完成' }));
    expect(onPatch).toHaveBeenCalledWith('complete');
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
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('等待回答');
    expect(screen.queryByRole('button', { name: '恢复执行' })).not.toBeInTheDocument();
    // pause_reason 提示条保留（触发语境可见）
    expect(screen.getByText(/无人值守轮等待审批/)).toBeInTheDocument();
  });

  it('ask 挂起对齐：waitingAsk 仅 paused 生效（active 态不受影响），exec 挂起不算', () => {
    const { rerender } = render(
      <GoalCard goal={snap({ status: 'active' })} busy={false} waitingAsk />,
    );
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('进行中');
    rerender(
      <GoalCard goal={snap({ status: 'paused' })} busy={false} waitingAsk={false} />,
    );
    expect(screen.getByTestId('goal-status-label')).toHaveTextContent('已暂停');
    expect(screen.getByRole('button', { name: '恢复执行' })).toBeInTheDocument();
  });

  it('清除目标（后端联动批 3）：清除钮 → 行内确认 → 确认回调 onClear', async () => {
    const onClear = vi.fn();
    render(<GoalCard goal={snap({})} busy={false} onClear={onClear} />);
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
    await userEvent.click(screen.getByTestId('goal-clear'));
    await userEvent.click(screen.getByRole('button', { name: '取消' }));
    expect(onClear).not.toHaveBeenCalled();
  });

  it('complete 终态清除保持可达：常规钮组隐藏但清除钮在（显式换目标通道）', () => {
    render(<GoalCard goal={snap({ status: 'complete' })} busy={false} />);
    expect(screen.queryByRole('button', { name: '标记完成' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '暂停' })).not.toBeInTheDocument();
    expect(screen.getByTestId('goal-clear')).toBeInTheDocument();
  });

  it('complete 终态：暂停/标记完成钮均不渲染（CASE ① 冻结语义）', () => {
    render(<GoalCard goal={snap({ status: 'complete' })} busy={false} onPatch={vi.fn()} />);
    expect(screen.queryByRole('button', { name: '暂停' })).toBeNull();
    expect(screen.queryByRole('button', { name: '标记完成' })).toBeNull();
    expect(screen.queryByRole('button', { name: '确认完成' })).toBeNull();
  });

  it('paused 态：标记完成仍可达（终态化出口），恢复钮并存', () => {
    render(<GoalCard goal={snap({ status: 'paused' })} busy={false} onPatch={vi.fn()} onResume={vi.fn()} />);
    expect(screen.getByRole('button', { name: '标记完成' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '恢复执行' })).toBeInTheDocument();
  });
});
