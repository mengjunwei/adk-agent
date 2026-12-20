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
    await waitFor(() => expect(screen.getAllByText(/已创建/).length).toBeGreaterThan(0));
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
describe('AccountsPage 归属租户摘要列（E 件归属标注⑤）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  const account = (id: string, name: string, tenants: Array<{ id: string; name: string }>) => ({
    id,
    username: name,
    displayName: name,
    isPlatformAdmin: false,
    disabled: false,
    createdAt: '2026-12-19T08:00:00Z',
    tenants,
  });

  it('形态：单租户显名称、多租户显计数、无归属显 —（平台域恒显，无三档语境）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<AccountsPage />, { path: '/platform/accounts', route: '/platform/accounts', client: { listAccounts: vi.fn().mockResolvedValue([
      account('a-1', '无归属号', []),
      account('a-2', '单租户号', [{ id: 't-1', name: '租户一' }]),
      account('a-3', '多租户号', [{ id: 't-1', name: '租户一' }, { id: 't-2', name: '租户二' }]),
    ]) } });
    await waitFor(() => expect(screen.getAllByText('无归属号').length).toBeGreaterThan(0));
    expect(screen.getByRole('columnheader', { name: '归属租户' })).toBeInTheDocument();
    // 单租户行：名称直显
    expect(screen.getByText('租户一')).toBeInTheDocument();
    // 多租户行：计数形态（title 悬浮全量名）
    expect(screen.getByText('2 个租户')).toBeInTheDocument();
    expect(screen.getByText('2 个租户')).toHaveAttribute('title', '租户一、租户二');
  });
});
