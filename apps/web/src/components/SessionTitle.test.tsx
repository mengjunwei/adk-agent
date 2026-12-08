import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { SessionTitle } from '@/components/SessionTitle';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

function okResponse(body: unknown): Response {
  return new Response(JSON.stringify({ code: 0, message: 'ok', data: body }), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

function renderTitle(client: ApiClient, title: string | null, sid = 'abcdefgh-1234') {
  return render(
    <ApiClientProvider client={client}>
      <SessionTitle sessionId={sid} title={title} />
    </ApiClientProvider>,
  );
}

describe('SessionTitle 会话改名（审计 P2 #7）', () => {
  it('默认纯展示：标题 + hover 编辑图标（tooltip），非 input', () => {
    renderTitle(new ApiClient({ baseURL: '', fetchImpl: vi.fn() }), 'p2 改名会话');
    const t = screen.getByTestId('session-title');
    expect(t).toHaveTextContent('p2 改名会话');
    expect(t).toHaveAttribute('title', '点击修改会话名');
    expect(screen.queryByTestId('session-title-input')).not.toBeInTheDocument();
  });

  it('无标题回落会话 id 前缀兜底', () => {
    renderTitle(new ApiClient({ baseURL: '', fetchImpl: vi.fn() }), null);
    expect(screen.getByTestId('session-title')).toHaveTextContent('会话 abcdefgh');
  });

  it('点击进编辑态，Enter 提交 PATCH（只带 title）并回显新名', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(okResponse({ title: '新名字' }));
    renderTitle(new ApiClient({ baseURL: '', fetchImpl }), '旧名字');
    await userEvent.click(screen.getByTestId('session-title'));
    const input = screen.getByTestId('session-title-input');
    expect(input).toHaveValue('旧名字');
    await userEvent.clear(input);
    await userEvent.type(input, '新名字');
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(fetchImpl).toHaveBeenCalledTimes(1);
    });
    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/sessions/abcdefgh-1234');
    expect(init.method).toBe('PATCH');
    expect(JSON.parse(String(init.body))).toEqual({ title: '新名字', modelId: null, settings: null });
    // 回包回显：编辑态退出、新名呈现
    await waitFor(() => {
      expect(screen.getByTestId('session-title')).toHaveTextContent('新名字');
    });
  });

  it('Esc 取消编辑（不发请求、回显不变）', async () => {
    const fetchImpl = vi.fn();
    renderTitle(new ApiClient({ baseURL: '', fetchImpl }), '旧名字');
    await userEvent.click(screen.getByTestId('session-title'));
    const input = screen.getByTestId('session-title-input');
    await userEvent.clear(input);
    await userEvent.type(input, '改一半');
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByTestId('session-title-input')).not.toBeInTheDocument();
    expect(screen.getByTestId('session-title')).toHaveTextContent('旧名字');
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it('空白标题不提交（trim 后为空直接退出编辑）', async () => {
    const fetchImpl = vi.fn();
    renderTitle(new ApiClient({ baseURL: '', fetchImpl }), '旧名字');
    await userEvent.click(screen.getByTestId('session-title'));
    const input = screen.getByTestId('session-title-input');
    await userEvent.clear(input);
    await userEvent.type(input, '   ');
    await userEvent.keyboard('{Enter}');
    expect(fetchImpl).not.toHaveBeenCalled();
    expect(screen.queryByTestId('session-title-input')).not.toBeInTheDocument();
  });
});
