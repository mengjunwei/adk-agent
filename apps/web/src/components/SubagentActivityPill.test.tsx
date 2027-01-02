// activity 胶囊测试（胶囊组重构批）：聚合统计纯函数（活跃中 N/已结束 N/失败 P
// 口径锁定）+ 胶囊统计文案渲染 + Popover 行列表（逐行图标/名称/running 停止钮/
// 终态状态文案）+ 行点击分屏 + 停止钮 stopPropagation + Esc/外点关闭 +
// 通知统计兜底 + 无 onCancel 停止位不渲染。断言纪律与既有组件测试一致：
// 中文文案、testid 寻址、中文注释。
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import {
  SubagentActivityPill,
  activityCapsuleLabel,
  subagentCapsuleStats,
} from '@/components/SubagentActivityPill';
import type { SubagentSnapshot } from '@/api/types';

/** 快照夹具（wire v4 生成物；createdAt 以 now 偏移构造可断言时长）。 */
function snap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
  return {
    id: 'sa-1',
    name: '调查员',
    agent: 'root',
    status: 'running',
    mode: 'fresh',
    sessionId: 'subagent-sa-1',
    parentSessionId: 'p-1',
    depth: 1,
    runs: 1,
    task: '调查依赖问题',
    resultPreview: null,
    errorPreview: null,
    toolCount: null,
    currentTool: null,
    diffStats: null,
    notifyParent: true,
    createdAt: new Date(Date.now() - 65_000).toISOString(),
    updatedAt: new Date().toISOString(),
    ...overrides,
  };
}

/** Portal 面板行在 document.body 下——寻址辅助。 */
function panel() {
  return screen.getByTestId('subagent-activity-panel');
}

describe('subagentCapsuleStats 聚合统计（纯函数口径锁定；item 337 B1）', () => {
  it('活跃=queued+running+waitingForHuman+parked；已结束=completed+failed+cancelled；失败单列', () => {
    const stats = subagentCapsuleStats([
      snap({ id: 'a', status: 'running' }),
      snap({ id: 'b', status: 'queued' }),
      snap({ id: 'c', status: 'completed' }),
      snap({ id: 'd', status: 'failed' }),
      snap({ id: 'e', status: 'cancelled' }),
      snap({ id: 'f', status: 'parked' }),
      snap({ id: 'g', status: 'waitingForHuman' }),
    ]);
    // B1 修正：waitingForHuman/parked 计入活跃（停靠审批不再「活跃中 0」）
    expect(stats).toEqual({ active: 4, ended: 3, failed: 1 });
  });

  it('空集全零；纯停靠审批态计活跃（owner 真机「活跃中 0」根修）', () => {
    expect(subagentCapsuleStats([])).toEqual({ active: 0, ended: 0, failed: 0 });
    expect(subagentCapsuleStats([snap({ status: 'waitingForHuman' })])).toEqual({
      active: 1,
      ended: 0,
      failed: 0,
    });
    expect(subagentCapsuleStats([snap({ status: 'parked' })])).toEqual({
      active: 1,
      ended: 0,
      failed: 0,
    });
  });
});

describe('activityCapsuleLabel 文案组装', () => {
  it('活跃优先：活跃中 N；无活跃有终态：已结束 N；空集 null（不挂）', () => {
    expect(activityCapsuleLabel({ active: 2, ended: 3 })).toBe('活跃中 2');
    expect(activityCapsuleLabel({ active: 0, ended: 3 })).toBe('已结束 3');
    expect(activityCapsuleLabel({ active: 0, ended: 0 })).toBeNull();
  });
});

describe('SubagentActivityPill 胶囊渲染', () => {
  it('renders_stats_label：活跃中 N 统计文案（StatusCapsule activity 形态）', () => {
    render(
      <SubagentActivityPill
        subagents={[snap({}), snap({ id: 'sa-2', status: 'queued' })]}
      />,
    );
    const pill = screen.getByTestId('subagent-activity-pill');
    expect(pill).toHaveAttribute('data-status-capsule', 'activity');
    expect(pill).toHaveAttribute('data-state', 'closed');
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('活跃中 2');
    // 无失败无次级段
    expect(pill.querySelector('[data-status-capsule-secondary]')).toBeNull();
  });

  it('ended_and_failed_stats：无活跃 → 已结束 N · 失败 P 次级段', () => {
    render(
      <SubagentActivityPill
        subagents={[
          snap({ id: 'c', status: 'completed' }),
          snap({ id: 'd', status: 'failed' }),
        ]}
      />,
    );
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('已结束 2');
    expect(screen.getByTestId('subagent-activity-pill')).toHaveTextContent('· 失败 1');
  });

  it('notice_stats_fallback：快照空 + 通知统计 → 已结束计数兜底（历史回放场景）', () => {
    render(
      <SubagentActivityPill subagents={[]} noticeStats={{ ended: 4, failed: 2 }} />,
    );
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('已结束 4');
    expect(screen.getByTestId('subagent-activity-pill')).toHaveTextContent('· 失败 2');
  });

  it('notice_stats_not_override：快照在场时通知统计不顶替（快照事实源优先）', () => {
    render(
      <SubagentActivityPill
        subagents={[snap({ id: 'r', status: 'running' })]}
        noticeStats={{ ended: 4, failed: 2 }}
      />,
    );
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('活跃中 1');
    // 快照无失败——次级段不出现（通知失败计数不混入）
    expect(screen.getByTestId('subagent-activity-pill').textContent).not.toContain('失败');
  });
});

describe('SubagentActivityPill Popover 行列表', () => {
  it('opens_panel_rows：点击弹面板——活跃行停止钮 + 终态行状态文案 + 活跃排前', async () => {
    render(
      <SubagentActivityPill
        subagents={[
          snap({ id: 'c1', status: 'completed', name: '写作者', createdAt: new Date(Date.now() - 10_000).toISOString() }),
          snap({ id: 'r1', status: 'running', name: '调查员', createdAt: new Date(Date.now() - 60_000).toISOString() }),
        ]}
        onCancel={() => Promise.resolve()}
        onOpenTools={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    const rows = screen.getAllByTestId('subagent-activity-row');
    expect(rows).toHaveLength(2);
    // noUncheckedIndexedAccess：显式守卫窄化（缺行即失败）
    const activeRow = rows[0];
    const endedRow = rows[1];
    if (!activeRow || !endedRow) throw new Error('行列表缺失：活跃/终态行应齐备');
    // 活跃排前：首行 = running 调查员（停止钮在场）
    expect(activeRow).toHaveTextContent('调查员');
    expect(activeRow.querySelector('[data-testid="subagent-stop-btn"]')).not.toBeNull();
    // 终态行 = 状态文案（已完成）无停止钮
    expect(endedRow).toHaveTextContent('写作者');
    expect(endedRow.querySelector('[data-testid="subagent-stop-btn"]')).toBeNull();
    expect(endedRow.querySelector('[data-testid="subagent-row-status"]')).toHaveTextContent('已完成');
  });

  it('row_click_opens_split：行点击分屏回调；停止钮 stopPropagation 不误触', async () => {
    const onOpenTools = vi.fn();
    const onCancel = vi.fn(() => Promise.resolve());
    render(
      <SubagentActivityPill
        subagents={[snap({})]}
        onOpenTools={onOpenTools}
        onCancel={onCancel}
      />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    // 行主体点击 → 分屏
    fireEvent.click(screen.getByTestId('subagent-activity-row'));
    expect(onOpenTools).toHaveBeenCalledTimes(1);
    // 停止钮点击：stopPropagation——分屏不误触，停止直接回调（参照规格无确认）
    fireEvent.click(screen.getByTestId('subagent-stop-btn'));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onOpenTools).toHaveBeenCalledTimes(1);
  });

  it('esc_and_outside_close：Esc 与面板外点击关闭', async () => {
    render(<SubagentActivityPill subagents={[snap({})]} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('subagent-activity-panel')).toBeNull();
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    fireEvent(document.body, new MouseEvent('mousedown', { bubbles: true }));
    expect(screen.queryByTestId('subagent-activity-panel')).toBeNull();
  });

  it('no_cancel_no_stop_ui：无 onCancel 时 running 行退化为状态文案（可选依赖）', async () => {
    render(<SubagentActivityPill subagents={[snap({})]} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(screen.getByTestId('subagent-activity-row')).toBeInTheDocument();
    expect(screen.queryByTestId('subagent-stop-btn')).toBeNull();
    expect(screen.getByTestId('subagent-row-status')).toHaveTextContent('运行中');
  });

  it('queued_row_stops_too：queued 行同样挂停止钮（活跃集=queued+running）', async () => {
    render(
      <SubagentActivityPill
        subagents={[snap({ status: 'queued' })]}
        onCancel={() => Promise.resolve()}
      />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(screen.getByTestId('subagent-stop-btn')).toBeInTheDocument();
  });

  it('waiting_row_goto_btn：waitingForHuman 行挂「去处理」钮——统计计入活跃 + 点击开分屏（B2 入口）', async () => {
    const onOpenTools = vi.fn();
    render(
      <SubagentActivityPill
        subagents={[snap({ status: 'waitingForHuman', name: '审批停靠' })]}
        onOpenTools={onOpenTools}
        onCancel={() => Promise.resolve()}
      />,
    );
    // B1：停靠审批计入活跃——胶囊主文案「活跃中 1」（不再反显「活跃中 0」）
    expect(screen.getByTestId('subagent-activity-count')).toHaveTextContent('活跃中 1');
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    const row = screen.getByTestId('subagent-activity-row');
    expect(row).toHaveTextContent('审批停靠');
    const goto = screen.getByTestId('subagent-goto-btn');
    expect(goto).toHaveTextContent('去处理');
    expect(goto.getAttribute('aria-label')).toBe('去处理子代理 审批停靠 的审批');
    // 去处理点击：开分屏回调（stopPropagation 不二次触发）
    fireEvent.click(goto);
    expect(onOpenTools).toHaveBeenCalledTimes(1);
  });

  it('parked_row_status_label：parked 行无停止无去处理——状态文案「已停靠」（活跃集内非交互行）', async () => {
    render(<SubagentActivityPill subagents={[snap({ status: 'parked' })]} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(screen.queryByTestId('subagent-stop-btn')).toBeNull();
    expect(screen.queryByTestId('subagent-goto-btn')).toBeNull();
    expect(screen.getByTestId('subagent-row-status')).toHaveTextContent('已停靠');
  });

  it('waiting_row_active_first：waitingForHuman 行排活跃组首位（与 running 同组排序）', async () => {
    render(
      <SubagentActivityPill
        subagents={[
          snap({ id: 'done', status: 'completed', name: '写作者', createdAt: new Date(Date.now() - 5_000).toISOString() }),
          snap({ id: 'wait', status: 'waitingForHuman', name: '审批停靠', createdAt: new Date(Date.now() - 60_000).toISOString() }),
        ]}
        onOpenTools={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    const rows = screen.getAllByTestId('subagent-activity-row');
    const first = rows[0];
    if (!first) throw new Error('行列表缺失');
    expect(first).toHaveTextContent('审批停靠');
  });
});
