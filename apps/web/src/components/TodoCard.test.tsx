//! TodoCard 渲染测试（ZCode 逆向规格锚定）：三态计数/进行时 activeForm/优先级
//! 徽标/completed 划线；todoItemsOf 解析（响应 items 优先、args 回落、字段兜底）。
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { TodoCard } from '@/components/TodoCard';
import { todoItemsOf } from '@/utils/toolDisplay';

describe('TodoCard', () => {
  it('三态计数与行面：完成划线 / 进行中显 activeForm / 优先级徽标', () => {
    render(
      <TodoCard
        items={[
          { id: 't1', content: '读文档', status: 'completed' },
          {
            id: 't2',
            content: '写报告',
            status: 'in_progress',
            activeForm: '正在写报告',
            priority: 'high',
          },
          { id: 't3', content: '发邮件', status: 'pending' },
        ]}
      />,
    );
    expect(screen.getByTestId('todo-summary').textContent).toContain('1/3 已完成');
    expect(screen.getByTestId('todo-summary').textContent).toContain('进行中 1');
    const items = screen.getAllByTestId('todo-item');
    expect(items.map((el) => el.getAttribute('data-status'))).toEqual([
      'completed',
      'in_progress',
      'pending',
    ]);
    expect(screen.getByTestId('todo-active-form').textContent).toBe('正在写报告');
    expect(screen.getByTestId('todo-priority').textContent).toBe('high');
  });
});

describe('todoItemsOf', () => {
  it('响应 items 优先；响应缺席回落 args.items；字段兜底与状态归一', () => {
    const items = todoItemsOf({
      items: [{ content: 'A', status: 'in-progress' }, { title: 'B' }],
    });
    expect(items).not.toBeNull();
    expect(items?.[0]).toMatchObject({ id: 't1', content: 'A', status: 'in_progress' });
    // 字段兜底（title）+ 缺省 status=pending + 自动编号
    expect(items?.[1]).toMatchObject({ id: 't2', content: 'B', status: 'pending' });

    // 响应回落 args
    const fromArgs = todoItemsOf(null, JSON.stringify({ items: [{ content: 'C' }] }));
    expect(fromArgs?.[0]).toMatchObject({ content: 'C', status: 'pending' });

    // 非清单形态
    expect(todoItemsOf({ items: [] })).toBeNull();
    expect(todoItemsOf(null, JSON.stringify({ command: 'x' }))).toBeNull();
  });
});
