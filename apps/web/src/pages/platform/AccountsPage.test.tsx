// AccountsPage：列表渲染 + 创建交互 + 权限门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AccountsPage } from '@/pages/platform/AccountsPage';
import { makeMeFixture, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('AccountsPage', () => {
  it('渲染账号列表（用户名/显示名/平台管理员标记）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<AccountsPage />, {
      path: '/platform/accounts',
      route: '/platform/accounts',
      client: {
        listAccounts: vi.fn().mockResolvedValue([
          { id: 'u-a', username: 'alice', displayName: '爱丽丝', isPlatformAdmin: true },
          { id: 'u-b', username: 'bob', displayName: '', isPlatformAdmin: false },
        ]),
      },
    });
    await waitFor(() => expect(screen.getByText('alice')).toBeInTheDocument());
    expect(screen.getByText('爱丽丝')).toBeInTheDocument();
    // isPlatformAdmin 标记列（FE1b Tag 化：平台管理员 → accent Tag）
    expect(screen.getByText('平台管理员')).toBeInTheDocument();
    expect(screen.getAllByText('普通账号').length).toBe(1);
    // displayName 空串展示占位
    expect(screen.getAllByText('—').length).toBeGreaterThanOrEqual(1);
  });

  it('持 user:manage 时新建账号：提交调 createAccount（displayName 空省略）并刷新', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const createAccount = vi.fn().mockResolvedValue({ id: 'u-c' });
    const listAccounts = vi
      .fn()
      .mockResolvedValueOnce([{ id: 'u-a', username: 'alice', displayName: '爱丽丝', isPlatformAdmin: false }])
      .mockResolvedValueOnce([
        { id: 'u-a', username: 'alice', displayName: '爱丽丝', isPlatformAdmin: false },
        { id: 'u-c', username: 'carol', displayName: '', isPlatformAdmin: false },
      ]);
    renderPage(<AccountsPage />, {
      path: '/platform/accounts',
      route: '/platform/accounts',
      client: { listAccounts, createAccount },
    });
    await waitFor(() => expect(screen.getByText('新建账号')).toBeInTheDocument());
    await userEvent.click(screen.getByText('新建账号'));
    await userEvent.type(screen.getByLabelText('用户名'), 'carol');
    await userEvent.type(screen.getByLabelText('初始密码'), 'secret-1');
    // 显示名留空：请求体不携带 undefined 字段
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createAccount).toHaveBeenCalledTimes(1));
    expect(createAccount).toHaveBeenCalledWith({ username: 'carol', password: 'secret-1', displayName: undefined });
    await waitFor(() => expect(screen.getByText('carol')).toBeInTheDocument());
    await waitFor(() => expect(screen.getByTestId('toast-success')).toHaveTextContent('账号已创建'));
  });

  it('无 user:manage 时新建入口不渲染，但列表可读', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: false }));
    renderPage(<AccountsPage />, {
      path: '/platform/accounts',
      route: '/platform/accounts',
      client: { listAccounts: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(screen.getByText('暂无账号')).toBeInTheDocument());
    expect(screen.queryByText('新建账号')).not.toBeInTheDocument();
  });
});
