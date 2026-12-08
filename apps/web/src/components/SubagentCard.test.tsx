// 子代理状态卡最小 UI 测试（subagent P3 Task 6 + 样式对齐批）：七态徽标映射 +
// 头部点击 toggle 展开/收起 + 状态图标语义。断言纪律与既有组件测试一致：中文
// 文案、testid 寻址、中文注释。
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { SubagentCard } from '@/components/SubagentCard';
import type { SubagentSnapshot } from '@/api/types';

/** Router 包裹渲染（头部挂子会话 Link——路由上下文必需）。opts.onOpenTools：
 * 分屏触发回调（分屏交互批——点击即回调，宿主页承载 URL 同步）。 */
function renderCard(subagent: SubagentSnapshot, opts?: { onOpenTools?: (s: SubagentSnapshot) => void }) {
  return render(
    <MemoryRouter>
      <SubagentCard subagent={subagent} onOpenTools={opts?.onOpenTools} />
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

  it('renders_status_glyph：状态图标语义映射（运行中旋转环/完成✓/失败圆叉/其余圆点）', () => {
    // 对齐参照头部图标锚：running=loader 圆环（motion-safe 旋转动画）、
    // completed=check 对勾、failed=error 圆叉、queued=灰圆点
    const glyphOf = (status: string) => {
      const { unmount } = renderCard(snap({ status }));
      const el = screen.getByTestId('subagent-status-icon');
      const glyph = el.getAttribute('data-glyph');
      // SVG 元素 className 是 SVGAnimatedString——取 class 属性断言
      const cls = el.getAttribute('class') ?? '';
      unmount();
      return { glyph, cls };
    };
    expect(glyphOf('running').glyph).toBe('loader');
    expect(glyphOf('running').cls).toContain('animate-spin');
    expect(glyphOf('completed').glyph).toBe('check');
    expect(glyphOf('completed').cls).toContain('text-[var(--done)]');
    expect(glyphOf('failed').glyph).toBe('error');
    expect(glyphOf('failed').cls).toContain('text-[var(--error)]');
    expect(glyphOf('queued').glyph).toBe('dot');
    // 未知态兜圆点（与徽标兜灰同口径）
    expect(glyphOf('future_state').glyph).toBe('dot');
  });

  it('toggles_expand_via_head_click：头部点击展开全文（任务+结果+error），再点收起', async () => {
    const long = '根因分析结果'.repeat(60); // 超过截断窗的长结果
    const task = '多行任务说明\n第二行细节';
    renderCard(snap({ task, resultPreview: long, errorPreview: '预算耗尽被中止' }));
    const head = screen.getByTestId('subagent-head');
    // 默认收起：全文不直接可见（仅预览前段单行截断），aria-expanded=false
    expect(head).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText(long)).toBeNull();
    expect(screen.queryByTestId('subagent-body')).toBeNull();
    // error 红显（收起态单行截断仍有 alert 语义）
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('预算耗尽被中止');
    expect(alert.className).toContain('red');
    // 点击头部展开：任务全文（多行保留——\s 正则容 whitespace 归一）+ 结果全文
    await userEvent.click(head);
    expect(head).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByTestId('subagent-body')).toBeInTheDocument();
    expect(screen.getByText(long)).toBeInTheDocument();
    expect(screen.getByTestId('subagent-body')).toHaveTextContent(/多行任务说明\s+第二行细节/);
    // 键盘可达：聚焦后 Enter 收起
    head.focus();
    await userEvent.keyboard('{Enter}');
    expect(head).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText(long)).toBeNull();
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

  it('opens_split_via_callback：工具流入口改分屏触发（回调上报整卡快照，不跳页不开新标签）', () => {
    // 分屏交互批（用户裁定：对齐参照实现的分屏形态——撤跳页/新标签）：入口从
    // <a target=_blank> 改为按钮，点击回调上报快照（URL 同步由宿主 ChatPage 承担）
    const seen: SubagentSnapshot[] = [];
    const fixture = snap({ sessionId: 'subagent-sa-9' });
    renderCard(fixture, { onOpenTools: (s) => seen.push(s) });
    const entry = screen.getByTestId('subagent-session-link');
    // 按钮语义：无 href / 无 target（撤跳页与 _blank）
    expect(entry.tagName).toBe('BUTTON');
    expect(entry).not.toHaveAttribute('href');
    expect(entry).not.toHaveAttribute('target');
    expect(entry).toHaveTextContent('工具流 →');
    expect(entry).toHaveAttribute('title', '分屏查看子会话 subagent-sa-9 的完整工具调用流');
    // 点击回调上报整卡快照（宿主页用 sessionId 写 URL、name/status 填面板头）
    fireEvent.click(entry);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBe(fixture);
  });

  it('callback_click_does_not_toggle：点击工具流入口不误触头部 toggle（stopPropagation 保留）', () => {
    renderCard(snap({ resultPreview: '短结果' }), { onOpenTools: () => {} });
    const head = screen.getByTestId('subagent-head');
    // 点击入口（stopPropagation）：不触发 toggle，保持收起
    fireEvent.click(screen.getByTestId('subagent-session-link'));
    expect(head).toHaveAttribute('aria-expanded', 'false');
  });

  it('entry_without_callback：无 onOpenTools 时入口渲染但点击无副作用（可选依赖）', () => {
    // 回调缺省（未来非会话页复用）不炸：入口恒显，点击仅吞掉
    renderCard(snap({}));
    const entry = screen.getByTestId('subagent-session-link');
    expect(entry.tagName).toBe('BUTTON');
    expect(() => fireEvent.click(entry)).not.toThrow();
    expect(screen.getByTestId('subagent-head')).toHaveAttribute('aria-expanded', 'false');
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
