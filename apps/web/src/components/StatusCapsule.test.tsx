// StatusCapsule 测试（胶囊组重构批）：通用胶囊结构（data-status-capsule /
// data-state / grid 三段）、组内互斥单开（开一关它）、组外自持开合、Popover
// 开闭（toggle / Esc / 外点）、activity 计数文案形态、attention scrollIntoView。
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { StatusCapsule, StatusCapsuleGroup } from '@/components/StatusCapsule';

function capsule(overrides?: Partial<{ id: string; label: string; secondary: string }>) {
  return (
    <StatusCapsule
      id={overrides?.id ?? 'goal'}
      icon={<span data-testid="cap-icon" />}
      label={overrides?.label ?? '目标摘要'}
      secondary={overrides?.secondary}
      testId={`cap-${overrides?.id ?? 'goal'}`}
      labelTestId={`label-${overrides?.id ?? 'goal'}`}
    >
      <div data-testid={`panel-${overrides?.id ?? 'goal'}`}>面板内容</div>
    </StatusCapsule>
  );
}

describe('StatusCapsule 胶囊本体', () => {
  it('结构锚：data-status-capsule / closed 初态 / label 与 secondary 段', () => {
    render(<StatusCapsuleGroup>{capsule({ secondary: '5m 30s' })}</StatusCapsuleGroup>);
    const btn = screen.getByTestId('cap-goal');
    expect(btn).toHaveAttribute('data-status-capsule', 'goal');
    expect(btn).toHaveAttribute('data-state', 'closed');
    expect(btn).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByTestId('label-goal')).toHaveTextContent('目标摘要');
    expect(screen.getByText('5m 30s')).toHaveAttribute(
      'data-status-capsule-secondary',
      'true',
    );
    // 组容器锚（参照 composer-status-row 形态）
    expect(screen.getByTestId('composer-status-row')).toBeInTheDocument();
  });

  it('初态不弹面板；点击开 → data-state=open + 面板在场，再点关', () => {
    render(<StatusCapsuleGroup>{capsule()}</StatusCapsuleGroup>);
    expect(screen.queryByTestId('panel-goal')).toBeNull();
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'open');
    expect(screen.getByTestId('panel-goal')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.queryByTestId('panel-goal')).toBeNull();
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'closed');
  });

  it('activity id：主文案+次级同 span（data-activity-summary-text 计数形态）', () => {
    render(
      <StatusCapsuleGroup>
        {capsule({ id: 'activity', label: '活跃中 2', secondary: '· 失败 1' })}
      </StatusCapsuleGroup>,
    );
    // 主文案与次级同 span（data-activity-summary-text 计数形态——非独立 grid 列）
    const summary = document.querySelector('[data-activity-summary-text]');
    expect(summary).not.toBeNull();
    expect(summary).toHaveTextContent('活跃中 2');
    expect(summary).toHaveTextContent('· 失败 1');
    expect(screen.getByText('· 失败 1')).toHaveAttribute(
      'data-status-capsule-secondary',
      'true',
    );
  });

  it('tone：warning/destructive 语义色类；无 children 不弹面板不挂 haspopup', () => {
    render(
      <StatusCapsuleGroup>
        <StatusCapsule
          id="w"
          icon={<span />}
          label="预算耗尽"
          tone="warning"
          testId="cap-w"
        />
      </StatusCapsuleGroup>,
    );
    expect(screen.getByTestId('cap-w')).toHaveClass('text-[var(--warn)]');
    expect(screen.getByTestId('cap-w')).not.toHaveAttribute('aria-haspopup');
    fireEvent.click(screen.getByTestId('cap-w'));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('attention：置位时胶囊 scrollIntoView（nearest）', () => {
    const spy = vi.fn();
    Element.prototype.scrollIntoView = spy;
    render(
      <StatusCapsuleGroup>
        {capsule({ secondary: undefined })}
      </StatusCapsuleGroup>,
    );
    // 渲染期 attention 未传——stub 已换 spy，挂一个 attention 胶囊验证调用
    render(
      <StatusCapsuleGroup>
        <StatusCapsule
          id="a"
          icon={<span />}
          label="新条目"
          attention
          testId="cap-a"
        />
      </StatusCapsuleGroup>,
    );
    expect(spy).toHaveBeenCalledWith({ block: 'nearest', inline: 'nearest' });
  });
});

describe('StatusCapsuleGroup 互斥单开', () => {
  it('开 A 关 B：同时只开一枚（context 受控 openId）', () => {
    render(
      <StatusCapsuleGroup>
        {capsule({ id: 'goal' })}
        {capsule({ id: 'activity', label: '活跃中 1' })}
      </StatusCapsuleGroup>,
    );
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'open');
    expect(screen.getByTestId('panel-goal')).toBeInTheDocument();
    expect(screen.getByTestId('cap-activity')).toHaveAttribute('data-state', 'closed');
    // 开 activity → goal 自动关（互斥单开）
    fireEvent.click(screen.getByTestId('cap-activity'));
    expect(screen.getByTestId('cap-activity')).toHaveAttribute('data-state', 'open');
    expect(screen.getByTestId('panel-activity')).toBeInTheDocument();
    expect(screen.queryByTestId('panel-goal')).toBeNull();
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'closed');
  });

  it('Esc 关闭组内开启的胶囊', () => {
    render(
      <StatusCapsuleGroup>
        {capsule({ id: 'goal' })}
        {capsule({ id: 'activity', label: '活跃中 1' })}
      </StatusCapsuleGroup>,
    );
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.getByTestId('panel-goal')).toBeInTheDocument();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('panel-goal')).toBeNull();
    // 互斥态归零——再开 A 时 B 不残留开启
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'closed');
  });

  it('外点（mousedown 面板外）关闭', () => {
    render(
      <StatusCapsuleGroup>{capsule({ id: 'goal' })}</StatusCapsuleGroup>,
    );
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.getByTestId('panel-goal')).toBeInTheDocument();
    fireEvent(document.body, new MouseEvent('mousedown', { bubbles: true }));
    expect(screen.queryByTestId('panel-goal')).toBeNull();
  });
});

describe('StatusCapsule 组外独立渲染', () => {
  it('无 context 时自持开合态（点击开/关正常）', () => {
    render(capsule({ id: 'goal' }));
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.getByTestId('cap-goal')).toHaveAttribute('data-state', 'open');
    expect(screen.getByTestId('panel-goal')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('cap-goal'));
    expect(screen.queryByTestId('panel-goal')).toBeNull();
  });
});
