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
