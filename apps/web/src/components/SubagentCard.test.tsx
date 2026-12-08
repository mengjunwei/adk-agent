// 子代理状态卡最小 UI 测试（subagent P3 Task 6）：七态徽标映射 + 长结果预览
// 折叠展开两要素渲染。断言纪律与既有组件测试一致：中文文案、testid 寻址、中文注释。
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { SubagentCard } from '@/components/SubagentCard';
import type { SubagentSnapshot } from '@/api/types';

/** Router 包裹渲染（头部挂子会话 Link——路由上下文必需）。 */
function renderCard(subagent: SubagentSnapshot) {
  return render(
    <MemoryRouter>
      <SubagentCard subagent={subagent} />
    </MemoryRouter>,
  );
}

/** SubagentSnapshot 夹具（wire v4 生成物；与 chat.test.ts 同款口径）。 */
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
    createdAt: '2026-12-06T00:00:00Z',
    updatedAt: '2026-12-06T00:00:00Z',
    ...overrides,
  };
}

describe('SubagentCard', () => {
  it('renders_seven_status_badges：七态各渲染对应徽标文案（未知值兜灰）', () => {
    // 七态 → 中文徽标文案映射（框架 SubagentStatus::as_str() camelCase 串）
    const cases: Array<[string, string]> = [
      ['queued', '排队中'],
      ['running', '运行中'],
      ['waitingForHuman', '等待人工'],
      ['parked', '已停靠'],
      ['completed', '已完成'],
      ['failed', '失败'],
      ['cancelled', '已取消'],
    ];
    for (const [status, label] of cases) {
      const { unmount } = renderCard(snap({ status }));
      expect(screen.getByTestId('subagent-status-label')).toHaveTextContent(label);
      unmount();
    }
    // 未知 status 兜灰直显原串（协议前向兼容——新态旧客户端不炸）
    renderCard(snap({ status: 'future_state' }));
    expect(screen.getByTestId('subagent-status-label')).toHaveTextContent('future_state');
  });

  it('collapses_result_preview：长结果默认折叠，点击展开全文；error 红显', async () => {
    const long = '根因分析结果'.repeat(60); // 超过截断窗的长结果
    const { rerender } = renderCard(snap({ resultPreview: long }));
    // 默认折叠：全文不直接可见（仅预览前段），展开按钮在
    expect(screen.queryByText(long)).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: '展开结果' }));
    expect(screen.getByText(long)).toBeInTheDocument();
    // 折回
    await userEvent.click(screen.getByRole('button', { name: '收起' }));
    expect(screen.queryByText(long)).toBeNull();
    // error 红显：errorPreview 渲染为红色警示条
    rerender(
      <MemoryRouter>
        <SubagentCard subagent={snap({ errorPreview: '预算耗尽被中止' })} />
      </MemoryRouter>,
    );
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('预算耗尽被中止');
    expect(alert.className).toContain('red');
  });

  it('renders_fork_badge_only_for_fork_mode：mode=fork 显示 Fork 徽标，fresh 无徽标', () => {
    // fork 徽标可见（fork Task 4 最小消费——纯展示，不影响七态徽标）
    const { unmount } = render(
      <MemoryRouter>
        <SubagentCard subagent={snap({ mode: 'fork' })} />
      </MemoryRouter>,
    );
    expect(screen.getByTestId('subagent-mode-badge')).toHaveTextContent('Fork');
    unmount();
    // fresh（缺省态）不渲染徽标——视觉零噪音
    render(
      <MemoryRouter>
        <SubagentCard subagent={snap({ mode: 'fresh' })} />
      </MemoryRouter>,
    );
    expect(screen.queryByTestId('subagent-mode-badge')).toBeNull();
  });

  it('renders_session_link：子会话工具流入口链接（隔离会话消息流 = 工具流通道）', () => {
    renderCard(snap({ sessionId: 'subagent-sa-9' }));
    const link = screen.getByTestId('subagent-session-link');
    expect(link).toHaveAttribute('href', '#/sessions/sa-9');
    expect(link).toHaveAttribute('title', '打开子会话 subagent-sa-9 查看完整工具调用流');
    expect(link).toHaveTextContent('工具流 →');
    expect(link).toHaveAttribute('target', '_blank');
  });

  it('批 5 三字段：toolCount/currentTool/diffStats 渲染（缺席不渲染零噪音）', () => {
    const { rerender } = renderCard(
      snap({
        status: 'running',
        toolCount: 6n,
        currentTool: 'shell: cargo test --workspace…',
        diffStats: { files: 2n, additions: 12n, deletions: 3n },
      }),
    );
    expect(screen.getByTestId('subagent-tool-count')).toHaveTextContent('· 6 工具');
    expect(screen.getByTestId('subagent-current-tool')).toHaveTextContent(
      '当前: shell: cargo test --workspace…',
    );
    const diff = screen.getByTestId('subagent-diffstats');
    expect(diff).toHaveTextContent('2 个文件');
    expect(diff).toHaveTextContent('+12');
    expect(diff).toHaveTextContent('−3');
    // 缺席（统计面查询降级 None）不渲染
    rerender(
      <MemoryRouter><SubagentCard subagent={snap({ status: 'queued' })} /></MemoryRouter>,
    );
    expect(screen.queryByTestId('subagent-tool-count')).not.toBeInTheDocument();
    expect(screen.queryByTestId('subagent-current-tool')).not.toBeInTheDocument();
    expect(screen.queryByTestId('subagent-diffstats')).not.toBeInTheDocument();
  });
});
