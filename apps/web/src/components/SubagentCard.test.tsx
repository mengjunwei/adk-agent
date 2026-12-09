// 子代理来源标注条目最小 UI 测试（形态重构批 + 组件代码级规格修正断言适配）：
// 七态灰字映射 + 来源标注整行（可换行/title 三态）+ 正文在场 + 状态图标语义 +
// 整行点击分屏回调。断言纪律与既有组件测试一致：中文文案、testid 寻址、中文注释。
import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { SubagentCard } from '@/components/SubagentCard';
import type { SubagentSnapshot } from '@/api/types';

/** Router 包裹渲染（无路由触面——纯展示组件；保留包裹与既有批一致）。opts.onOpenTools：
 * 分屏触发回调（整行点击即回调，宿主页承载 URL 同步）。 */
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
  it('renders_seven_status_labels：七态各渲染对应灰字文案（未知值兜灰）', () => {
    // 七态 → 中文灰字文案映射（框架 SubagentStatus::as_str() camelCase 串——
    // 参照来源标注行 subtle 形态：状态由图标色 + 灰字文案承载，彩底徽标撤除）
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

  it('renders_source_annotation_row：来源标注整行形态——「来自子智能体：{name} · {task}」+ title 三态 + error 在场', () => {
    // 组件代码级规格修正锚：标注行 = w-full 整行摘要 subtle 灰字（非徽标非
    // 卡片头不加大壳）；title =「来自子智能体：{agent} · {task}」；error 红条
    // alert 语义直接在场
    renderCard(snap({ task: '调查依赖问题', resultPreview: '短结果', errorPreview: '预算耗尽被中止' }));
    // 标注行文本（名称 + 任务描述）
    expect(screen.getByTestId('subagent-session-link')).toHaveTextContent(
      '来自子智能体：调查员 · 调查依赖问题',
    );
    // title 三态形态（agent + task）
    expect(screen.getByTestId('subagent-session-link')).toHaveAttribute(
      'title',
      '来自子智能体：root · 调查依赖问题',
    );
    // 正文（短结果直接在场——不达折叠阈值）
    expect(screen.getByText('短结果')).toBeInTheDocument();
    // error 红条 alert 语义在场
    expect(screen.getByRole('alert')).toHaveTextContent('预算耗尽被中止');
  });

  it('task_annotation_clamped：标注行两行截断（数千字 task 不刷屏——全文 hover title 在场）', () => {
    // 分屏面板渲染适配批：task 全文直出的标注行是正文墙（真机 01a2589e 数千字
    // prompt 实证）——line-clamp-2 收口为摘要行
    const longTask = '调研任务描述'.repeat(200);
    renderCard(snap({ task: longTask }));
    const annotation = screen.getByTestId('subagent-session-link');
    // 截断形态类在场（line-clamp-2）
    expect(annotation.textContent).toContain('来自子智能体：调查员');
    const clampEl = annotation.querySelector('.line-clamp-2');
    expect(clampEl).not.toBeNull();
    // 全文 hover title 在场（agent + task 原文）
    expect(annotation).toHaveAttribute('title', `来自子智能体：root · ${longTask}`);
  });

  it('result_long_text_folded：长 result 默认折叠（400 字预览 + 展开全文钮——BODY_FOLD 同款）', () => {
    // 数千字报告全文直出刷屏实证差评（真机 01a2589e 2374-3200 字）——默认收起
    const full = '记忆机制调研结论'.repeat(80); // 1280 字 > 阈值 400
    renderCard(snap({ resultPreview: full }));
    // 折叠态：仅 400 字前缀预览在场（全文不直出）
    const preview = full.slice(0, 400);
    expect(screen.getByText((_, el) => !!el?.textContent?.startsWith(preview))).toBeTruthy();
    expect(screen.queryByText(full)).toBeNull();
    // 展开钮（字数标注）→ 点击后全文在场 + 收起钮
    fireEvent.click(screen.getByTestId('subagent-result-toggle'));
    expect(screen.getByText(full)).toBeInTheDocument();
    expect(screen.getByTestId('subagent-result-toggle')).toHaveTextContent('收起');
    // 收起回 400 字预览
    fireEvent.click(screen.getByTestId('subagent-result-toggle'));
    expect(screen.queryByText(full)).toBeNull();
  });

  it('result_toggle_no_bubble：折叠钮点击不触发行点击（钮是文本操作语义——不开分屏）', () => {
    const full = '结论段'.repeat(300); // 900 字 > 阈值
    const seen: SubagentSnapshot[] = [];
    renderCard(snap({ resultPreview: full }), { onOpenTools: (s) => seen.push(s) });
    fireEvent.click(screen.getByTestId('subagent-result-toggle'));
    expect(seen).toHaveLength(0);
    // 展开态下行点击仍开分屏
    fireEvent.click(screen.getByTestId('subagent-session-link'));
    expect(seen).toHaveLength(1);
  });

  it('renders_status_glyph：状态图标语义映射（运行中旋转环/完成✓/失败圆叉/其余圆点）', () => {
    // 对齐参照行式图标锚：running=loader 圆环（motion-safe 旋转动画）、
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
    // 未知态兜圆点（与灰字兜底同口径）
    expect(glyphOf('future_state').glyph).toBe('dot');
  });

  it('renders_fork_badge_only_for_fork_mode：mode=fork 显示 Fork 徽标，fresh 无徽标', () => {
    // fork 徽标可见（fork Task 4 最小消费——纯展示，不影响状态灰字）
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

  it('opens_split_via_row_click：整行点击分屏触发（回调上报整卡快照，不跳页不开新标签）', () => {
    // 规格修正（参照交互：点条目 → 右侧分栏）：整行即入口（无展开步骤——
    // 折叠语义撤除后点击行直接回调）；无 href/target（撤跳页与 _blank）
    const seen: SubagentSnapshot[] = [];
    const fixture = snap({ sessionId: 'subagent-sa-9' });
    renderCard(fixture, { onOpenTools: (s) => seen.push(s) });
    const entry = screen.getByTestId('subagent-session-link');
    expect(entry.tagName).toBe('DIV');
    expect(entry).not.toHaveAttribute('href');
    expect(entry).not.toHaveAttribute('target');
    fireEvent.click(entry);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBe(fixture);
    // 键盘可达：聚焦后 Enter 触发同一回调
    fireEvent.keyDown(entry, { key: 'Enter' });
    expect(seen).toHaveLength(2);
  });

  it('row_click_without_callback：无 onOpenTools 时整行可点但无副作用（可选依赖）', () => {
    // 回调缺省（未来非会话页复用）不炸：点击仅吞掉
    renderCard(snap({}));
    const entry = screen.getByTestId('subagent-session-link');
    expect(() => fireEvent.click(entry)).not.toThrow();
    expect(() => fireEvent.keyDown(entry, { key: ' ' })).not.toThrow();
  });

  it('批 5 三字段元信息行渲染：toolCount/currentTool/diffStats（缺席不渲染零噪音）', () => {
    // 行式重构：批 5 进度信号保留元信息行（在途可见——不折叠）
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
