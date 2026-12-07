import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ToolCard } from '@/components/ToolCard';
import type { ToolCallItem } from '@/state/chat';

function item(overrides: Partial<ToolCallItem>): ToolCallItem {
  return {
    kind: 'tool',
    id: 't1',
    callId: 'c-1',
    tool: 'shell',
    status: 'ok',
    summary: '',
    ...overrides,
  };
}

// jsdom 无剪贴板：mock writeText（测试「已复制」反馈与写入口径）
const writeText = vi.fn().mockResolvedValue(undefined);
beforeEach(() => {
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText },
    configurable: true,
  });
});
afterEach(() => {
  writeText.mockClear();
  vi.useRealTimers();
});

describe('ToolCard 语义化', () => {
  it('running 态显示渐变执行动词（shell → 正在执行命令）', () => {
    render(<ToolCard item={item({ status: 'running' })} />);
    expect(screen.getByText('正在执行命令')).toBeInTheDocument();
    // 不再出现旧版 spinner 停留文案
    expect(screen.queryByText('执行中…')).not.toBeInTheDocument();
  });

  it('ok 态显示语义标题：shell 显示命令文本、read_file 显示路径', () => {
    const { rerender } = render(
      <ToolCard item={item({ args: '{"command":"cargo build"}' })} />,
    );
    expect(screen.getByText('执行命令 · cargo build')).toBeInTheDocument();
    rerender(
      <ToolCard
        item={item({ tool: 'read_file', args: '{"path":"src/main.rs"}' })}
      />,
    );
    expect(screen.getByText('读取文件 · src/main.rs')).toBeInTheDocument();
  });

  it('ok 态完成对勾、无 summary 块（成功静默）', () => {
    render(<ToolCard item={item({ status: 'ok' })} />);
    expect(screen.getByText('✓')).toBeInTheDocument();
    expect(screen.queryByText(/失败/)).not.toBeInTheDocument();
  });

  it('failed 态红显错误摘要（回放 summary 派生非空）', () => {
    render(<ToolCard item={item({ status: 'failed', summary: '命令返回非零' })} />);
    expect(screen.getByText('失败')).toBeInTheDocument();
    expect(screen.getByText('命令返回非零')).toBeInTheDocument();
  });

  it('held 确认挂起态：中性"等待用户回答"，不渲染失败红标', () => {
    // ask_user 挂起等待语义（response status=confirmation_pending）非失败——
    // 红色失败卡与等待回答事实自相矛盾（用户实测死锁链一环）
    render(
      <ToolCard
        item={item({ status: 'held', summary: "Tool 'ask_user' is waiting for the user's reply" })}
      />,
    );
    expect(screen.getByText('等待用户回答')).toBeInTheDocument();
    expect(screen.queryByText('失败')).not.toBeInTheDocument();
    // 等待原因以中性 summary 预览可见（非红块）
    expect(screen.getByText(/waiting for the user's reply/)).toBeInTheDocument();
  });

  it('unknown 孤儿终态：中性灰"结果未记录"，不渲染 running 标记', () => {
    // 回放层已把空名派生为可辨识标签（"文件操作 · a.rs"）——ToolCard 直接收派生标签
    render(
      <ToolCard item={item({ status: 'unknown', tool: '文件操作 · a.rs' })} />,
    );
    expect(screen.getByText('结果未记录')).toBeInTheDocument();
    expect(screen.getByText('文件操作 · a.rs')).toBeInTheDocument();
  });
});

describe('ToolCard 可展开卡体', () => {
  it('shell ok 卡：主行点击展开命令块（$ 提示符 + 命令文本 + 复制）与输出块（summary）', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard item={item({ args: '{"command":"cargo build"}', summary: '' })} />,
    );
    // 收起态：无卡体
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-body')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card-cmd')).toHaveTextContent('$');
    expect(screen.getByTestId('tool-card-cmd')).toHaveTextContent('cargo build');
    // 无 summary 不渲染输出块；流式完成 summary 到位 → 展开（open 保持）后输出块出现
    expect(screen.queryByTestId('tool-card-output')).not.toBeInTheDocument();
    rerender(
      <ToolCard item={item({ args: '{"command":"cargo build"}', summary: '编译完成' })} />,
    );
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('编译完成');
  });

  it('短命令不渲染「展开命令」钳制钮，超长命令点击展开/收起切换', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard item={item({ args: '{"command":"ls -la"}' })} />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.queryByTestId('tool-card-cmd-toggle')).not.toBeInTheDocument();
    rerender(<ToolCard item={item({ args: `{"command":"${'x'.repeat(200)}"}` })} />);
    const toggle = screen.getByTestId('tool-card-cmd-toggle');
    expect(toggle).toHaveTextContent('展开命令');
    await user.click(toggle);
    expect(screen.getByTestId('tool-card-cmd-toggle')).toHaveTextContent('收起');
    await user.click(screen.getByTestId('tool-card-cmd-toggle'));
    expect(screen.getByTestId('tool-card-cmd-toggle')).toHaveTextContent('展开命令');
  });

  it('复制按钮：写入剪贴板并显示「已复制」反馈', async () => {
    // user-event v14 会用自身 clipboard stub 接管 navigator.clipboard（vi.fn 不可见），
    // 故断言行为面：点击后按钮进入「已复制」反馈态（写入成功路径）
    const user = userEvent.setup({ writeToClipboard: true });
    render(<ToolCard item={item({ args: '{"command":"cargo build"}' })} />);
    await user.click(screen.getByTestId('tool-card-head'));
    await user.click(screen.getAllByTestId('copy-btn')[0] as Element);
    await waitFor(() => expect(screen.getByText('已复制')).toBeInTheDocument());
    // 反馈 1s 后自动恢复「复制」由 setTimeout 承担（时间推进恢复行为不另测）
  });

  it('write_file：展开体含路径行与内容块；edit_file 的 old/new 进参数段', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard
        item={item({
          tool: 'write_file',
          args: JSON.stringify({ path: 'a/b.txt', content: 'hello\nworld' }),
        })}
      />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-path')).toHaveTextContent('a/b.txt');
    expect(screen.getByTestId('tool-card-content')).toHaveTextContent('hello');
    expect(screen.queryByTestId('tool-card-params')).not.toBeInTheDocument();
    // rerender 到 edit_file（展开态保持，单实例无双卡）：无 content 键 → 内容块消失；
    // old/new 不属专段键 → 落「参数」段
    rerender(
      <ToolCard
        item={item({
          tool: 'edit_file',
          args: JSON.stringify({ path: 'a.rs', old: 'foo', new: 'bar' }),
        })}
      />,
    );
    expect(screen.getByTestId('tool-card-path')).toHaveTextContent('a.rs');
    expect(screen.queryByTestId('tool-card-content')).not.toBeInTheDocument();
    const params = screen.getByTestId('tool-card-params');
    expect(params).toHaveTextContent('"old": "foo"');
    expect(params).toHaveTextContent('"new": "bar"');
  });

  it('其余工具（grep_files）：参数段 JSON 格式化展示 pattern', async () => {
    const user = userEvent.setup();
    render(
      <ToolCard item={item({ tool: 'grep_files', args: '{"pattern":"TODO","path":"src"}' })} />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    const params = screen.getByTestId('tool-card-params');
    expect(params).toHaveTextContent('"pattern": "TODO"');
    expect(params).toHaveTextContent('"path": "src"');
  });

  it('无可展开内容（running 无 args/输出）不渲染 chevron、点击不出卡体', async () => {
    const user = userEvent.setup();
    render(<ToolCard item={item({ status: 'running' })} />);
    expect(screen.queryByTestId('tool-card-chevron')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
  });

  it('chevron 反映展开态（aria-expanded + 旋转类），再点收起', async () => {
    const user = userEvent.setup();
    render(<ToolCard item={item({ args: '{"command":"ls"}' })} />);
    const head = screen.getByTestId('tool-card-head');
    expect(head).toHaveAttribute('aria-expanded', 'false');
    await user.click(head);
    expect(head).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByTestId('tool-card-chevron')).toHaveClass('rotate-90');
    await user.click(head);
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
  });

  it('inGroup（组内子卡）：隐藏状态标记与工具图标，展开体保留', async () => {
    const user = userEvent.setup();
    render(
      <ToolCard
        item={item({ args: '{"command":"ls"}', summary: 'ok-out' })}
        inGroup
      />,
    );
    expect(screen.queryByText('✓')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-icon')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-cmd')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('ok-out');
  });
});
