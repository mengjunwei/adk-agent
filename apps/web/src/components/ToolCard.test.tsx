import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetToolExpandMemo, ToolCard } from '@/components/ToolCard';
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
  // 模块级展开态记忆是跨用例共享状态：每用例后清空防污染（"展开不收起"用例的
  // 残留会让后续"默认收起"断言翻车——同 item.id 复用）
  resetToolExpandMemo();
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

  it('held 确认挂起态：ask 显示"等待用户回答"、shell 显示"等待审批"，不渲染失败红标', () => {
    // ask_user 挂起等待语义（response status=confirmation_pending）非失败——
    // 红色失败卡与等待回答事实自相矛盾（用户实测死锁链一环）
    render(
      <ToolCard
        item={item({
          tool: 'ask_user',
          status: 'held',
          summary: "Tool 'ask_user' is waiting for the user's reply",
        })}
      />,
    );
    expect(screen.getByText('等待用户回答')).toBeInTheDocument();
    expect(screen.queryByText('失败')).not.toBeInTheDocument();
    // 收起态纯标题行（用户裁定"默认都关闭"——等待态摘要不外显，非红块）
    expect(screen.queryByText(/waiting for the user's reply/)).not.toBeInTheDocument();
    // 卸载 ask 卡后再验 shell 分流文案（同屏双卡会互相命中对方药丸文本）
    cleanup();
    render(<ToolCard item={item({ status: 'held', summary: 'Command requires approval: rm -rf /tmp' })} />);
    expect(screen.getByText('等待审批')).toBeInTheDocument();
    expect(screen.queryByText('等待用户回答')).not.toBeInTheDocument();
  });

  it('unknown 孤儿终态：中性灰"结果未记录"，不渲染 running 标记', () => {
    // 回放层已把空名派生为可辨识标签（"文件操作 · a.rs"）——ToolCard 直接收派生标签
    render(
      <ToolCard item={item({ status: 'unknown', tool: '文件操作 · a.rs' })} />,
    );
    expect(screen.getByText('结果未记录')).toBeInTheDocument();
    expect(screen.getByText('文件操作 · a.rs')).toBeInTheDocument();
  });

  it('全状态卡 hover 提边统一（审计 P3：failed 红边分支不再缺席 hover:border）', () => {
    // 参照实现全状态卡 hover 均有 border-hover——此前三元只给 running/其余分支
    const { rerender } = render(<ToolCard item={item({ status: 'failed', summary: 'boom' })} />);
    expect(screen.getByTestId('tool-card').className).toContain('hover:border-[var(--border-hover)]');
    rerender(<ToolCard item={item({ status: 'ok' })} />);
    expect(screen.getByTestId('tool-card').className).toContain('hover:border-[var(--border-hover)]');
    rerender(<ToolCard item={item({ status: 'running' })} />);
    expect(screen.getByTestId('tool-card').className).toContain('hover:border-[var(--border-hover)]');
  });

  it('MCP 工具来源徽标（审计 P3 #20）：标题后小字胶囊渲染 slug，非 MCP 工具不渲染', () => {
    // mcp__{slug}__{tool} 前缀即来源信息（crates/mcp 命名形态）——无需后端 wire 扩展
    const { rerender } = render(
      <ToolCard item={item({ tool: 'mcp__fs__read_file', status: 'ok' })} />,
    );
    expect(screen.getByTestId('tool-source')).toHaveTextContent('fs');
    expect(screen.getByTestId('tool-source').className).toContain('tool-source');
    rerender(<ToolCard item={item({ tool: 'shell', status: 'ok' })} />);
    expect(screen.queryByTestId('tool-source')).not.toBeInTheDocument();
    // 组内子卡隐藏（随图标/状态标记同口径——组头已承载身份）
    render(<ToolCard item={item({ tool: 'mcp__fs__list', status: 'ok' })} inGroup />);
    expect(screen.queryByTestId('tool-source')).not.toBeInTheDocument();
  });
});

describe('ToolCard 运行中提示行与已中止终态（审计 P2 #5/#6）', () => {
  it('shell running 卡渲染琥珀执行提示行（参照 tool-running 横条形态）', () => {
    render(<ToolCard item={item({ status: 'running' })} />);
    expect(screen.getByTestId('tool-card-running')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card-running')).toHaveTextContent('正在沙箱中执行');
    // 渐变执行动词标题仍在（双通道：标题动词 + 卡底提示行）
    expect(screen.getByText('正在执行命令')).toBeInTheDocument();
  });

  it('非 shell running 卡不渲染沙箱提示行（渐变动词标题已承载运行反馈）', () => {
    render(<ToolCard item={item({ status: 'running', tool: 'read_file' })} />);
    expect(screen.queryByTestId('tool-card-running')).not.toBeInTheDocument();
    expect(screen.getByText('正在读取文件')).toBeInTheDocument();
  });

  it('终态卡不渲染执行提示行', () => {
    const { rerender } = render(<ToolCard item={item({ status: 'ok' })} />);
    expect(screen.queryByTestId('tool-card-running')).not.toBeInTheDocument();
    rerender(<ToolCard item={item({ status: 'failed', summary: 'boom' })} />);
    expect(screen.queryByTestId('tool-card-running')).not.toBeInTheDocument();
  });

  it('aborted 终态：中性灰「已中止」pill（不再套"等待审批"误导措辞）', () => {
    render(<ToolCard item={item({ status: 'aborted' })} />);
    expect(screen.getByTestId('tool-abort-pill')).toBeInTheDocument();
    expect(screen.getByTestId('tool-abort-pill')).toHaveTextContent('已中止');
    expect(screen.queryByText('等待审批')).not.toBeInTheDocument();
    expect(screen.queryByText('等待用户回答')).not.toBeInTheDocument();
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

  it('write_file：展开体含路径行与红绿 diff 视图（content 全 add）；edit_file old/new 进 diff', async () => {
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
    // diff 视图承载写入正文（content 块隐藏——同一写入不显示两遍）
    const diffEl = screen.getByTestId('tool-card-diff');
    expect(diffEl.querySelectorAll('.diff-line.add').length).toBe(2);
    expect(screen.queryByTestId('tool-card-content')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-card-params')).not.toBeInTheDocument();
    // rerender 到 edit_file（展开态保持，单实例无双卡）：old/new 构造 del/add diff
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
    expect(screen.getByTestId('tool-card-diff')).toHaveTextContent('foo');
    expect(screen.getByTestId('tool-card-diff')).toHaveTextContent('bar');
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

  it('inGroup（组内子卡）：隐藏状态标记与工具图标，点击展开体保留', async () => {
    const user = userEvent.setup();
    render(
      <ToolCard
        item={item({ args: '{"command":"ls"}', summary: 'ok-out' })}
        inGroup
      />,
    );
    expect(screen.queryByText('✓')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-icon')).not.toBeInTheDocument();
    // 收起态纯标题行（默认关闭——无预览行）
    expect(screen.queryByText('ok-out')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-cmd')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('ok-out');
  });
});

describe('ToolCard 输出区（默认收起纯标题行——用户裁定"默认都关闭"）', () => {
  it('finished 卡挂载即带 summary：默认收起纯标题行（卡头点击展开输出块）', async () => {
    const user = userEvent.setup();
    render(<ToolCard item={item({ args: '{"command":"ls -la"}', summary: 'total 0' })} />);
    // 默认收起：无卡体、无预览行（收起态=纯标题行）
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    expect(screen.queryByText('total 0')).not.toBeInTheDocument();
    // 点击卡头展开：输出块全文可见
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('total 0');
    expect(screen.getAllByText('total 0').length).toBe(1);
  });

  it('流式 running→finished：summary 到达保持收起（纯标题行），点击才展开全文', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard item={item({ args: '{"command":"cargo build"}', status: 'running', summary: '' })} />,
    );
    expect(screen.queryByTestId('tool-card-output')).not.toBeInTheDocument();
    // finished：summary 到达仍收起（默认关闭——不自动展开、无预览行）
    rerender(
      <ToolCard item={item({ args: '{"command":"cargo build"}', summary: '编译完成' })} />,
    );
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    expect(screen.queryByText('编译完成')).not.toBeInTheDocument();
    // 点击展开看全文
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('编译完成');
  });

  it('failed 卡收起态红块高调 + 复制入口；展开态输出块承载详情（红块隐藏防两显）', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard item={item({ status: 'failed', summary: '命令返回非零' })} />,
    );
    // 收起态：红块显示错误摘要 + 复制钮可达（hover 显现形态恒挂载）
    expect(screen.getByText('命令返回非零')).toBeInTheDocument();
    const collapseCopy = screen.getAllByTestId('copy-btn').length;
    expect(collapseCopy).toBeGreaterThanOrEqual(1);
    // 展开态：输出块承载错误详情，红块隐藏（同文两显防护）
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('命令返回非零');
    expect(screen.getAllByText('命令返回非零').length).toBe(1);
    // 再收起：红块高调回归
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    rerender(<ToolCard item={item({ status: 'failed', summary: '命令返回非零' })} />);
    expect(screen.getAllByText('命令返回非零').length).toBe(1);
  });

  it('收起态纯标题行：无预览无复制入口（展开态输出块才有复制）', () => {
    render(<ToolCard item={item({ summary: 'shell 输出文本' })} />);
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    // 收起态无摘要文本、无复制钮（复制入口随预览行一并撤除——对齐参照实现收起形态）
    expect(screen.queryByText('shell 输出文本')).not.toBeInTheDocument();
    expect(screen.queryByTestId('copy-btn')).not.toBeInTheDocument();
  });

  it('输出块形态（展开后）：5 行钳制内部滚动（shell-output 数值），复制钮右上角', async () => {
    const user = userEvent.setup();
    render(<ToolCard item={item({ summary: 'line1' })} />);
    await user.click(screen.getByTestId('tool-card-head'));
    const pre = screen.getByTestId('tool-card-output').querySelector('pre');
    expect(pre).not.toBeNull();
    expect(pre!.className).toContain('max-h-[calc(8.5em+24px)]');
    expect(pre!.className).toContain('overflow-auto');
    expect(pre!.className).toContain('tool-code');
    // 复制钮容器：absolute right/top 8px、z-1 同位
    const slot = screen.getByTestId('tool-card-output').querySelector('.absolute');
    expect(slot).not.toBeNull();
    expect(slot!.className).toContain('right-2');
    expect(slot!.className).toContain('top-2');
    expect(slot!.className).toContain('z-[1]');
  });

  it('输出块字数提示行（审计 P3 #19）：展开后「… 共 N 字」标注可得内容总量', async () => {
    const user = userEvent.setup();
    render(<ToolCard item={item({ summary: '编译完成' })} />);
    // 收起态不渲染提示行
    expect(screen.queryByTestId('tool-output-size')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-output-size')).toHaveTextContent('… 共 4 字');
  });

  it('held 等待态不呈输出块（等待回答语义非结果）', () => {
    render(
      <ToolCard
        item={item({ status: 'held', summary: "Tool 'ask_user' is waiting" })}
      />,
    );
    expect(screen.queryByTestId('tool-card-output')).not.toBeInTheDocument();
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
  });
});

describe('ToolCard 响应结构化能力（shell exit 码 / diff 视图 / 截图）', () => {
  it('shell ok 带 response.exitCode：头部「✓ exit N」安静行内（无退出码回落纯 ✓）', () => {
    const { rerender } = render(
      <ToolCard item={item({ response: { stdout: 'ok', stderr: '', exitCode: 0, timedOut: false } })} />,
    );
    expect(screen.getByText('✓ exit 0')).toBeInTheDocument();
    rerender(<ToolCard item={item({})} />);
    expect(screen.getByText('✓')).toBeInTheDocument();
    expect(screen.queryByText('✓ exit 0')).not.toBeInTheDocument();
  });

  it('shell failed 带 exitCode：红徽标「exit N」替代「失败」pill', () => {
    const first = render(
      <ToolCard
        item={{
          ...item({ status: 'failed', summary: '非零退出' }),
          response: { stdout: '', stderr: 'boom', exitCode: 101, timedOut: false },
        }}
      />,
    );
    expect(screen.getByText('exit 101')).toBeInTheDocument();
    expect(screen.queryByText('失败')).not.toBeInTheDocument();
    first.unmount();
    // 无 response（流式期）：回落「失败」pill
    render(<ToolCard item={item({ status: 'failed', summary: '非零退出' })} />);
    expect(screen.getByText('失败')).toBeInTheDocument();
  });

  it('write_file response.diff：展开体红绿 diff 行（add/del gutter 分类）且 content 块隐藏', async () => {
    const user = userEvent.setup();
    const diff = '--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n fn main() {\n-    let a = 1;\n+    let a = 2;\n }';
    render(
      <ToolCard
        item={{
          ...item({
            tool: 'edit_file',
            args: JSON.stringify({ path: 'x.rs', old: 'let a = 1;', new: 'let a = 2;' }),
            summary: '{"diff": "..."}',
          }),
          response: { diff },
        }}
      />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    const diffEl = screen.getByTestId('tool-card-diff');
    expect(diffEl).toBeInTheDocument();
    expect(diffEl.querySelector('.diff-line.del .diff-text')).toHaveTextContent('let a = 1;');
    expect(diffEl.querySelector('.diff-line.add .diff-text')).toHaveTextContent('let a = 2;');
    expect(diffEl.querySelector('.diff-line.hunk')).not.toBeNull();
    expect(diffEl.querySelector('.diff-line.meta')).not.toBeNull();
    // diff 命中 → content 块隐藏（同一写入不显示两遍）
    expect(screen.queryByTestId('tool-card-content')).not.toBeInTheDocument();
    // diff 命中 → 输出块跳过（summary 转义 JSON 不与 diff 视图同文两显——
    // 参照实现口径：diff 视图已渲染的写入类工具跳过结果 JSON）
    expect(screen.queryByTestId('tool-card-output')).not.toBeInTheDocument();
  });

  it('无 response 时 args 构造兜底：edit_file old/new → del/add，write_file content → 全 add', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <ToolCard
        item={item({ tool: 'edit_file', args: JSON.stringify({ path: 'x.rs', old: 'foo', new: 'bar' }) })}
      />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-diff')).toHaveTextContent('foo');
    expect(screen.getByTestId('tool-card-diff')).toHaveTextContent('bar');
    rerender(
      <ToolCard
        item={item({
          tool: 'write_file',
          args: JSON.stringify({ path: 'new.rs', content: 'line1\nline2' }),
        })}
      />,
    );
    const diffEl = screen.getByTestId('tool-card-diff');
    expect(diffEl.querySelectorAll('.diff-line.add').length).toBe(2);
    // args 无 content/old/new（read_file）：无 diff
    rerender(<ToolCard item={item({ tool: 'read_file', args: '{"path":"a.rs"}' })} />);
    expect(screen.queryByTestId('tool-card-diff')).not.toBeInTheDocument();
  });

  it('失败写入卡：不渲染 args 兜底伪成功 diff，错误详情输出块展开可见', async () => {
    // 失败的 write_file args 照常含写入字段——兜底曾渲染红绿 diff（成功暗示）
    // 并把错误详情挤出展开体（评审 CP-I2：错误详情展开态不可达）
    const user = userEvent.setup();
    render(
      <ToolCard
        item={{
          ...item({
            tool: 'write_file',
            status: 'failed',
            args: JSON.stringify({ path: 'x.rs', content: 'hello\nworld' }),
            summary: '{"error":"permission denied"}',
          }),
          response: { error: 'permission denied' },
        }}
      />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    // 断言一：失败态不渲染 diff（红绿=成功暗示）
    expect(screen.queryByTestId('tool-card-diff')).not.toBeInTheDocument();
    // 断言二：错误详情输出块恢复可达（此前被 diff 命中跳过条件挤出）
    expect(screen.getByTestId('tool-card-output')).toHaveTextContent('permission denied');
    // 成功态对照：同 args 走兜底渲染 diff（行为未回退；独立 id 隔离——
    // 同 id 会命中模块级展开态记忆，挂载即展开再点击反而收起）
    cleanup();
    render(
      <ToolCard
        item={item({
          id: 't2-ok',
          tool: 'write_file',
          status: 'ok',
          args: JSON.stringify({ path: 'x.rs', content: 'hello\nworld' }),
        })}
      />,
    );
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-diff')).toBeInTheDocument();
  });

  it('screenshot response {mimeType, base64}：图片常显（不进展开体）', () => {
    render(
      <ToolCard
        item={{
          ...item({ tool: 'screenshot' }),
          response: { mimeType: 'image/png', width: 8, height: 8, base64: 'A'.repeat(200) },
        }}
      />,
    );
    const shot = screen.getByTestId('tool-card-shot');
    const img = shot.querySelector('img');
    expect(img).not.toBeNull();
    expect(img!.getAttribute('src')).toContain('data:image/png;base64,');
    // 图片常显：无需展开卡体
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
  });
});

describe('ToolCard 展开态记忆（P1 审计 #3：虚拟化卸载重挂不归零）', () => {
  const CARD = () =>
    item({ id: 'memo-1', args: '{"command":"cargo build"}', summary: '编译完成' });

  it('展开→卸载→重挂：展开态保持（模块级 Set 跨实例存活）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCard item={CARD()} />);
    await user.click(screen.getByTestId('tool-card-head'));
    expect(screen.getByTestId('tool-card-body')).toBeInTheDocument();
    first.unmount();
    // 模拟虚拟化滚回重挂：全新组件实例、同 item.id——useState 归零被记忆兜住
    render(<ToolCard item={CARD()} />);
    expect(screen.getByTestId('tool-card-body')).toBeInTheDocument();
    expect(screen.getByTestId('tool-card-head')).toHaveAttribute('aria-expanded', 'true');
  });

  it('收起写回：展开→收起→重挂保持收起（toggle 双向同步 Set）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCard item={CARD()} />);
    await user.click(screen.getByTestId('tool-card-head'));
    await user.click(screen.getByTestId('tool-card-head'));
    first.unmount();
    render(<ToolCard item={CARD()} />);
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
    expect(screen.getByTestId('tool-card-head')).toHaveAttribute('aria-expanded', 'false');
  });

  it('resetToolExpandMemo 清空记忆：重挂回落默认收起（会话切换收口）', async () => {
    const user = userEvent.setup();
    const first = render(<ToolCard item={CARD()} />);
    await user.click(screen.getByTestId('tool-card-head'));
    first.unmount();
    resetToolExpandMemo();
    render(<ToolCard item={CARD()} />);
    expect(screen.queryByTestId('tool-card-body')).not.toBeInTheDocument();
  });
});
