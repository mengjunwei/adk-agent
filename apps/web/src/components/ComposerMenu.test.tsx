import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ComposerMenu, type ComposerMenuItem } from '@/components/ComposerMenu';

const ITEMS: ComposerMenuItem[] = [
  { value: '', title: '默认模型', desc: '跟随团队默认设置', selected: true },
  { value: 'm-1', title: 'GLM-5.4', desc: '智谱 · 团队默认' },
  { value: 'm-2', title: 'Claude Opus', desc: 'Anthropic' },
];

function setup(onSelect = vi.fn()) {
  render(
    <ComposerMenu
      testid="menu"
      ariaLabel="切换模型"
      trigger={<span>默认模型</span>}
      items={ITEMS}
      onSelect={onSelect}
    />,
  );
  return { onSelect };
}

describe('ComposerMenu 富菜单基座（composer 控件 zcode 化批）', () => {
  it('初始收起：浮层不在，触发器 aria-expanded=false', () => {
    setup();
    const trigger = screen.getByRole('button', { name: '切换模型' });
    expect(trigger).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });

  it('点击触发器展开：三项 title/desc 上墙，选中项带勾选（aria-checked）', async () => {
    setup();
    await userEvent.click(screen.getByRole('button', { name: '切换模型' }));
    const menu = screen.getByRole('menu');
    expect(menu).toBeInTheDocument();
    // 触发器占位文本与菜单项 title 同文本 → 计数版（触发器+菜单项 ≥2）
    expect(screen.getAllByText('默认模型').length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText('跟随团队默认设置')).toBeInTheDocument();
    expect(screen.getByText('GLM-5.4')).toBeInTheDocument();
    expect(screen.getByText('智谱 · 团队默认')).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: /默认模型/ })).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('menuitem', { name: /GLM-5.4/ })).toHaveAttribute('aria-checked', 'false');
  });

  it('分组头条目：非交互组头渲染（会话配置三组共用浮层）', async () => {
    render(
      <ComposerMenu
        testid="cfg"
        ariaLabel="会话控制"
        trigger={<span>默认策略</span>}
        items={[
          { value: '', title: '', group: '任务类型' },
          { value: 'a', title: '通用' },
          { value: '', title: '', group: '审批策略' },
          { value: 'b', title: '总是确认' },
        ]}
        onSelect={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByTestId('cfg-trigger'));
    expect(screen.getByTestId('cfg-group-任务类型')).toBeInTheDocument();
    expect(screen.getByTestId('cfg-group-审批策略')).toBeInTheDocument();
    // 组头不是 menuitem（不可点选）
    expect(screen.getAllByRole('menuitem')).toHaveLength(2);
    expect(screen.getByText('通用')).toBeInTheDocument();
  });

  it('内联 pill 段：组头含当前值标签+pill 行选中高亮，点 pill 回调且浮层不关', async () => {
    const onSelect = vi.fn();
    render(
      <ComposerMenu
        testid="cfg"
        ariaLabel="会话配置"
        trigger={<span>会话配置</span>}
        items={[
          {
            value: '',
            title: '',
            group: '思考等级',
            currentLabel: '中',
            pills: [
              { value: 'thinkingLevel:off', label: '关闭' },
              { value: 'thinkingLevel:medium', label: '中', selected: true },
              { value: 'thinkingLevel:high', label: '高' },
            ],
          },
        ]}
        onSelect={onSelect}
      />,
    );
    await userEvent.click(screen.getByTestId('cfg-trigger'));
    const section = screen.getByTestId('cfg-group-思考等级');
    expect(section).toHaveTextContent('思考等级');
    expect(section).toHaveTextContent('中');
    expect(screen.getByTestId('cfg-pill-thinkingLevel:medium')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('cfg-pill-thinkingLevel:off')).toHaveAttribute('aria-pressed', 'false');
    await userEvent.click(screen.getByTestId('cfg-pill-thinkingLevel:high'));
    expect(onSelect).toHaveBeenCalledWith('thinkingLevel:high');
    // pill 即改即存不关浮层（连续调节语义）
    expect(screen.getByRole('menu')).toBeInTheDocument();
  });

  it('点选项：回调带 value 且浮层收起', async () => {
    const { onSelect } = setup();
    await userEvent.click(screen.getByRole('button', { name: '切换模型' }));
    await userEvent.click(screen.getByRole('menuitem', { name: /Claude Opus/ }));
    expect(onSelect).toHaveBeenCalledWith('m-2');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });

  it('Esc 关闭浮层', async () => {
    setup();
    await userEvent.click(screen.getByRole('button', { name: '切换模型' }));
    expect(screen.getByRole('menu')).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' });
    // Esc 由 document 层监听（基座挂 keydown）——直接断言收起
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });

  it('点外关闭：mousedown 落在根外收起，根内不误关', async () => {
    const { onSelect } = setup();
    await userEvent.click(screen.getByRole('button', { name: '切换模型' }));
    fireEvent.mouseDown(document.body);
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    // 再展开后根内 mousedown（触发器自身）不关闭
    await userEvent.click(screen.getByRole('button', { name: '切换模型' }));
    fireEvent.mouseDown(screen.getByRole('menu'));
    expect(screen.getByRole('menu')).toBeInTheDocument();
    expect(onSelect).not.toHaveBeenCalled();
  });
});
