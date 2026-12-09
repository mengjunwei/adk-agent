// 活跃聚合胶囊 + 列表面板最小 UI 测试（形态重构批）：胶囊计数实时渲染 +
// 点击弹面板（Portal）逐行条目（名称/已运行时长/停止钮）+ 行点击分屏回调 +
// 停止行内二次确认流 + Esc/外点关闭 + 无 onCancel 停止位不渲染。断言纪律与
// 既有组件测试一致：中文文案、testid 寻址、中文注释。
import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { SubagentActivityPill } from '@/components/SubagentActivityPill';
import { SubagentCard } from '@/components/SubagentCard';
import { subagentStatusMeta } from '@/components/SubagentCard';
import { formatWorkDuration } from '@/utils/chatFlow';
import type { SubagentSnapshot } from '@/api/types';

/** 活跃快照夹具（wire v4 生成物；createdAt 以 now 偏移构造可断言时长）。 */
function activeSnap(overrides: Partial<SubagentSnapshot>): SubagentSnapshot {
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

/** Portal 面板行在 document.body 下——within 寻址辅助。 */
function panel() {
  return screen.getByTestId('subagent-activity-panel');
}

describe('SubagentActivityPill', () => {
  it('renders_pill_count：胶囊计数实时渲染（活跃中 N——快照派生）', () => {
    render(
      <SubagentActivityPill
        active={[activeSnap({}), activeSnap({ id: 'sa-2', status: 'queued' })]}
      />,
    );
    expect(screen.getByTestId('subagent-activity-pill')).toHaveTextContent('活跃中 2');
    expect(screen.getByTestId('subagent-activity-pill')).toHaveAttribute('aria-expanded', 'false');
  });

  it('opens_panel_with_rows：点击胶囊弹列表面板（Portal）——逐行名称/已运行时长/停止钮', async () => {
    render(
      <SubagentActivityPill active={[activeSnap({})]} onCancel={() => Promise.resolve()} />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(screen.getByTestId('subagent-activity-pill')).toHaveAttribute('aria-expanded', 'true');
    expect(panel()).toBeInTheDocument();
    const row = screen.getByTestId('subagent-activity-row');
    expect(row).toHaveTextContent('调查员');
    // 已运行时长（createdAt=now-65s → 「已运行 1 分 5 秒」口径，tick 落差容 1s）
    expect(screen.getByTestId('subagent-activity-elapsed')).toHaveTextContent(
      /已运行 1 分 [56] 秒/,
    );
    // 停止钮在场（⛔ 圆叉图标语义——aria-label 可访问名）
    expect(screen.getByTestId('subagent-stop-btn')).toHaveAttribute('aria-label', '停止子代理 调查员');
    // 状态图标语义（running → loader）
    expect(screen.getByTestId('subagent-status-icon')).toHaveAttribute('data-glyph', 'loader');
  });

  it('row_click_opens_split：面板行主体点击 = 分屏回调上报（停止钮区不误触）', async () => {
    const seen: SubagentSnapshot[] = [];
    const fixture = activeSnap({});
    render(
      <SubagentActivityPill
        active={[fixture]}
        onOpenTools={(s) => seen.push(s)}
        onCancel={() => Promise.resolve()}
      />,
    );
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    // 行主体（row-open）点击上报同一快照对象
    fireEvent.click(screen.getByTestId('subagent-activity-row-open'));
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBe(fixture);
    // 停止钮进入的是确认态而非分屏回调（操作面互斥）
    fireEvent.click(screen.getByTestId('subagent-stop-btn'));
    expect(seen).toHaveLength(1);
    expect(screen.getByTestId('subagent-stop-confirm')).toBeInTheDocument();
  });

  it('stop_flow_with_inline_confirm：停止钮 → 行内二次确认 → 确认回调 / 取消回退', async () => {
    const onCancel = vi.fn<(s: SubagentSnapshot) => Promise<void>>(() => Promise.resolve());
    render(<SubagentActivityPill active={[activeSnap({})]} onCancel={onCancel} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    // 第一次点击：只进确认态（不触发回调——不可逆操作防误触）
    await userEvent.click(screen.getByTestId('subagent-stop-btn'));
    expect(screen.getByTestId('subagent-stop-confirm')).toBeInTheDocument();
    expect(onCancel).not.toHaveBeenCalled();
    // 确认停止：回调触发（快照寻址）+ 确认态收敛
    await userEvent.click(screen.getByTestId('subagent-stop-confirm-yes'));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onCancel.mock.calls[0]?.[0]?.id).toBe('sa-1');
    expect(screen.queryByTestId('subagent-stop-confirm')).toBeNull();
  });

  it('stop_confirm_decline：二次确认的取消钮回退（不触发回调）', async () => {
    const onCancel = vi.fn(() => Promise.resolve());
    render(<SubagentActivityPill active={[activeSnap({})]} onCancel={onCancel} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    await userEvent.click(screen.getByTestId('subagent-stop-btn'));
    await userEvent.click(screen.getByTestId('subagent-stop-confirm-no'));
    expect(onCancel).not.toHaveBeenCalled();
    expect(screen.queryByTestId('subagent-stop-confirm')).toBeNull();
    // 回退后停止钮仍在（可再次进入确认态）
    expect(screen.getByTestId('subagent-stop-btn')).toBeInTheDocument();
  });

  it('esc_and_outside_close：Esc 与面板外点击关闭', async () => {
    render(<SubagentActivityPill active={[activeSnap({})]} onCancel={() => Promise.resolve()} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    // Esc 关闭
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('subagent-activity-panel')).toBeNull();
    // 重开 + 面板外 mousedown 关闭（原生 dispatchEvent + act 包裹 setState——
    // fireEvent 事件映射面版本差异规避）
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    act(() => {
      document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    });
    expect(screen.queryByTestId('subagent-activity-panel')).toBeNull();
  });

  it('no_cancel_no_stop_ui：无 onCancel 时停止位不渲染（可选依赖——面板仍可用）', async () => {
    render(<SubagentActivityPill active={[activeSnap({})]} />);
    await userEvent.click(screen.getByTestId('subagent-activity-pill'));
    expect(panel()).toBeInTheDocument();
    expect(screen.queryByTestId('subagent-stop-btn')).toBeNull();
  });

  it('useElapsed_and_status_meta_reuse：时长格式化与状态元数据单源复用锚', () => {
    // 组件间单源纪律：formatWorkDuration / subagentStatusMeta 复用既有导出
    // （双源漂移禁绝）——锚定导入可用 + 基础口径
    expect(formatWorkDuration(185_000)).toBe('3 分 5 秒');
    expect(subagentStatusMeta('running').label).toBe('运行中');
    // SubagentCard 仍导出 StatusGlyphIcon（面板行图标单源）
    expect(typeof SubagentCard).toBe('function');
  });
});
