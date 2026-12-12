import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AccountPage } from '@/pages/AccountPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';
import { REMOTE_BASE_KEY } from '@/api/baseUrl';
import { setDesktopMode } from '@/env';

afterEach(() => {
  setDesktopMode(false);
});

function renderAccount(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/account']}>
        <Routes>
          <Route path="/account" element={<AccountPage />} />
          <Route path="/login" element={<div>登录页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

function plainClient(): ApiClient {
  return {
    httpFetch: vi.fn().mockResolvedValue(null),
    logout: vi.fn().mockResolvedValue(undefined),
  } as unknown as ApiClient;
}

describe('AccountPage', () => {
  it('登出调用 client.logout（B2 携带 refreshToken 吊销）清除 token 并跳转登录页', async () => {
    tokenStore.save('a', 'r');
    const client = plainClient();
    renderAccount(client);
    await userEvent.click(screen.getByRole('button', { name: '退出登录' }));
    await waitFor(() => expect(screen.getByText('登录页')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBeNull();
    expect(client.logout).toHaveBeenCalledTimes(1);
  });

  it('登出请求失败仍清除本地凭据并跳转登录页（静默降级，不阻塞退出）', async () => {
    tokenStore.save('a', 'r');
    const client = {
      httpFetch: vi.fn().mockResolvedValue(null),
      logout: vi.fn().mockRejectedValue(new Error('网络异常')),
    } as unknown as ApiClient;
    renderAccount(client);
    await userEvent.click(screen.getByRole('button', { name: '退出登录' }));
    await waitFor(() => expect(screen.getByText('登录页')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBeNull();
    expect(tokenStore.refreshToken).toBeNull();
  });

  it('浏览器模式保存远程地址写 localStorage 并提示刷新生效', async () => {
    renderAccount(plainClient());
    await userEvent.type(screen.getByLabelText('远程服务器地址'), 'https://node.example.com');
    await userEvent.click(screen.getByRole('button', { name: '保存地址' }));
    await waitFor(() => expect(screen.getByText('已保存，立即刷新后生效')).toBeInTheDocument());
    expect(localStorage.getItem(REMOTE_BASE_KEY)).toBe('https://node.example.com');
  });

  it('桌面模式隐藏远程地址配置', async () => {
    setDesktopMode(true);
    renderAccount(plainClient());
    expect(screen.queryByLabelText('远程服务器地址')).not.toBeInTheDocument();
    expect(screen.getByText('桌面模式：已连接本机内嵌服务')).toBeInTheDocument();
  });

  it('「显示思考过程」开关：缺省开，拨动即持久化（纯本地偏好）', async () => {
    localStorage.setItem('adk.showReasoning', '1');
    window.dispatchEvent(new StorageEvent('storage', { key: 'adk.showReasoning' }));
    renderAccount(plainClient());
    const toggle = screen.getByRole('switch', { name: '显示思考过程' });
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(
      screen.getByText('在消息流中展示完整的模型思考内容；关闭时每轮仍展示第一次思考。'),
    ).toBeInTheDocument();
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-checked', 'false');
    expect(localStorage.getItem('adk.showReasoning')).toBe('0');
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(localStorage.getItem('adk.showReasoning')).toBe('1');
  });
});
