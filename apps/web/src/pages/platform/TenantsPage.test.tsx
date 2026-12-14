// TenantsPage：列表渲染 + 创建交互 + 权限门控（A1 Task 5.2）。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TenantsPage } from '@/pages/platform/TenantsPage';
import { makeMeFixture, orgError, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('TenantsPage', () => {
  it('渲染租户列表（名称与 ID）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants: vi.fn().mockResolvedValue([{ id: 't-a', name: '租户甲' }]) },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    expect(screen.getByText('t-a')).toBeInTheDocument();
  });

  it('持 tenant:manage 时新建租户：提交调 createTenant 并刷新列表', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const createTenant = vi.fn().mockResolvedValue({ id: 't-b' });
    const listTenants = vi
      .fn()
      .mockResolvedValueOnce([{ id: 't-a', name: '租户甲' }])
      .mockResolvedValueOnce([
        { id: 't-a', name: '租户甲' },
        { id: 't-b', name: '租户乙' },
      ]);
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants, createTenant },
    });
    await waitFor(() => expect(screen.getAllByText('新建租户').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建租户')[0]!);
    await userEvent.type(screen.getByLabelText('租户名称'), '租户乙');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() => expect(createTenant).toHaveBeenCalledWith({ name: '租户乙' }));
    await waitFor(() => expect(screen.getByText('租户乙')).toBeInTheDocument());
    // 保存成功反馈（v2 第六节四色 toast）
    await waitFor(() => expect(screen.getAllByText(/租户「租户乙」已创建/).length).toBeGreaterThan(0));
  });

  it('分页恒渲染（v2 第四节）：空列表也显示分页器', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants: vi.fn().mockResolvedValue([]) },
    });
    await waitFor(() => expect(screen.getByText('暂无租户')).toBeInTheDocument());
    expect(screen.getByTestId('pagination')).toBeInTheDocument();
  });

  it('创建失败（1001 参数错误）错误条可读呈现且弹窗不关', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([]),
        createTenant: vi.fn().mockRejectedValue(orgError(1001, '租户名称不合法')),
      },
    });
    await waitFor(() => expect(screen.getAllByText('新建租户').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建租户')[0]!);
    await userEvent.type(screen.getByLabelText('租户名称'), '非法');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    // 错误条可读呈现（批5-1 antd Alert 断言面重写）
    await waitFor(() => expect(screen.getAllByText(/租户名称不合法/).length).toBeGreaterThan(0));
    // 弹窗仍开着（可修正重试）
    expect(screen.getByLabelText('租户名称')).toBeInTheDocument();
  });

  it('无 tenant:manage（普通用户）时新建入口不渲染，但列表可读', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: false, tenantPerms: ['menu:teams'] }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants: vi.fn().mockResolvedValue([{ id: 't-a', name: '租户甲' }]) },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    expect(screen.queryByText('新建租户')).not.toBeInTheDocument();
  });
});
