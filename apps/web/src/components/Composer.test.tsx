import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Composer } from '@/components/Composer';

function setup(running = false) {
  const onSend = vi.fn();
  const onSteer = vi.fn();
  const onCancel = vi.fn();
  render(<Composer running={running} onSend={onSend} onSteer={onSteer} onCancel={onCancel} />);
  return { onSend, onSteer };
}

describe('Composer Enter 发送', () => {
  it('Enter 无 Shift 触发发送并清空输入', async () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
    await userEvent.type(box, '你好{Enter}');
    expect(onSend).toHaveBeenCalledWith('你好');
    expect(box.value).toBe('');
  });

  it('Shift+Enter 换行不发送', async () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
    await userEvent.type(box, '第一行{Shift>}{Enter}{/Shift}');
    expect(onSend).not.toHaveBeenCalled();
    expect(box.value).toBe('第一行\n');
  });

  it('IME 组合期内 Enter 只确认候选词，不触发发送', () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    fireEvent.change(box, { target: { value: 'nihao' } });
    fireEvent.keyDown(box, { key: 'Enter', isComposing: true });
    expect(onSend).not.toHaveBeenCalled();
  });

  it('运行中 Enter 走 steer 通道', async () => {
    const { onSteer } = setup(true);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '换个思路{Enter}');
    expect(onSteer).toHaveBeenCalledWith('换个思路');
  });
});
