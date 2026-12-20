import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { LoginPage } from '@/pages/LoginPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';

// tokenStore 是模块级单例，内存态跨用例残留（setup 仅清 localStorage）：
// 每用例前置清空，保证"失败不清 token"断言不被前一用例的成功登录污染。
beforeEach(() => {
  tokenStore.clear();
});

// 注：vitest 5 的 ReturnType<typeof vi.fn> 宽化为 Mock<Procedure | Constructable>，
// 不可赋给 ApiClient 的 fetchImpl（typeof fetch）——这里直接用 typeof fetch。
function renderLogin(fetchImpl: typeof fetch) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/login']}>
        <Routes>
          <Route path="/login" element={<LoginPage />} />
          <Route path="/" element={<div>列表页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('LoginPage 本地账号登录', () => {
  it('登录成功保存 token 并跳转列表页', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":0,"message":"ok","data":{"accessToken":"a1","refreshToken":"r1"}}', {
        status: 200,
      }),
    );
    renderLogin(fetchImpl);
    await userEvent.type(screen.getByLabelText('用户名'), 'admin');
    await userEvent.type(screen.getByLabelText('密码'), 'secret');
    await userEvent.click(screen.getByRole('button', { name: '登录' }));
    await waitFor(() => expect(screen.getByText('列表页')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBe('a1');
  });

  it('登录失败展示错误信封 message', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(
        new Response('{"code":2003,"message":"用户名或密码错误"}', { status: 401 }),
      );
    renderLogin(fetchImpl);
    await userEvent.type(screen.getByLabelText('用户名'), 'admin');
    await userEvent.type(screen.getByLabelText('密码'), 'wrong');
    await userEvent.click(screen.getByRole('button', { name: '登录' }));
    await waitFor(() => expect(screen.getByText('用户名或密码错误')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBeNull();
  });

  it('4707 租户停用/软删拒绝：message 原样透出（口令正确语义，不混 2003 防探测文案）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":4707,"message":"所属租户已停用或已删除，无法登录"}', { status: 400 }),
    );
    renderLogin(fetchImpl);
    await userEvent.type(screen.getByLabelText('用户名'), 'admin');
    await userEvent.type(screen.getByLabelText('密码'), 'correct-pass');
    await userEvent.click(screen.getByRole('button', { name: '登录' }));
    // 4707 TENANT_INACTIVE 专属文案原样透出
    await waitFor(() =>
      expect(screen.getByText('所属租户已停用或已删除，无法登录')).toBeInTheDocument(),
    );
    // 与 2003 防探测文案不混淆展示
    expect(screen.queryByText('用户名或密码错误')).not.toBeInTheDocument();
    expect(tokenStore.accessToken).toBeNull();
  });
});
