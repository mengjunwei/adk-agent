// TenantsPage：列表渲染 + 创建/改名/删除交互 + 权限门控（A1 Task 5.2 + 租户管理扩展批）。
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
      client: { listTenants: vi.fn().mockResolvedValue([{ id: 't-a', name: '租户甲', status: 1, archivedAt: null }]) },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    expect(screen.getByText('t-a')).toBeInTheDocument();
  });

  it('持 tenant:manage 时新建租户：提交调 createTenant 并刷新列表', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const createTenant = vi.fn().mockResolvedValue({ id: 't-b' });
    const listTenants = vi
      .fn()
      .mockResolvedValueOnce([{ id: 't-a', name: '租户甲', status: 1, archivedAt: null }])
      .mockResolvedValueOnce([
        { id: 't-a', name: '租户甲', status: 1, archivedAt: null },
        { id: 't-b', name: '租户乙', status: 1, archivedAt: null },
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
      client: { listTenants: vi.fn().mockResolvedValue([{ id: 't-a', name: '租户甲', status: 1, archivedAt: null }]) },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    expect(screen.queryByText('新建租户')).not.toBeInTheDocument();
  });
});

describe('TenantsPage 行操作（租户管理扩展批）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  it('改名：弹窗预填当前名→保存 PATCH {name}→刷新列表+toast', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const patchTenant = vi.fn().mockResolvedValue({});
    const listTenants = vi
      .fn()
      .mockResolvedValueOnce([{ id: 't-a', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null }])
      .mockResolvedValueOnce([{ id: 't-a', name: '租户甲改', createdAt: '2026-12-19T08:00:00Z' }]);
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants, patchTenant },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '改名' }));
    const nameInput = await screen.findByLabelText('租户名称');
    expect(nameInput).toHaveValue('租户甲');
    await userEvent.clear(nameInput);
    await userEvent.type(nameInput, '租户甲改');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(patchTenant).toHaveBeenCalledWith('t-a', { name: '租户甲改' }));
    await waitFor(() => expect(screen.getByText('租户甲改')).toBeInTheDocument());
    await waitFor(() => expect(screen.getAllByText(/已改名/).length).toBeGreaterThan(0));
  });

  it('删除：软删确认弹窗（警示恢复 V1 无端点）→DELETE→刷新', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const deleteTenant = vi.fn().mockResolvedValue(undefined);
    const listTenants = vi
      .fn()
      .mockResolvedValueOnce([{ id: 't-a', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null }])
      .mockResolvedValueOnce([]);
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants, deleteTenant },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    // 软删警示（恢复 V1 无端点明示）
    expect(screen.getByText(/当前版本不支持恢复/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteTenant).toHaveBeenCalledWith('t-a'));
    await waitFor(() => expect(screen.getByText('暂无租户')).toBeInTheDocument());
  });

  it('连续删除：第一笔成功复位 pending → 第二行确认钮可点可成（D 件同形回归锚）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const deleteTenant = vi.fn().mockResolvedValue(undefined);
    const rows = [
      { id: 't-a', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
      { id: 't-b', name: '租户乙', createdAt: '2026-12-19T09:00:00Z', status: 1, archivedAt: null },
    ];
    const listTenants = vi.fn().mockResolvedValue(rows);
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants, deleteTenant },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    // 第一笔：删 t-a 成功
    await userEvent.click(screen.getAllByRole('button', { name: '删除' })[0]!);
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteTenant).toHaveBeenCalledWith('t-a'));
    // 成功路已关弹窗（busy 经 finally 复位；antd 关闭态保 DOM 断 hidden 语义）
    await waitFor(() => expect(screen.getByText(/当前版本不支持恢复/)).not.toBeVisible());
    // 第二笔：删 t-b——确认钮必须立即可点（不复现卡死）
    await userEvent.click(screen.getAllByRole('button', { name: '删除' })[1]!);
    const confirmBtn = screen.getByRole('button', { name: '确认删除' }) as HTMLButtonElement;
    expect(confirmBtn.disabled).toBe(false);
    await userEvent.click(confirmBtn);
    await waitFor(() => expect(deleteTenant).toHaveBeenCalledWith('t-b'));
  });

  it('删除失败重试：第一笔 reject 复位确认钮 → 第二笔可发（失败路不卡死后续）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    let deleteCalls = 0;
    const deleteTenant = vi.fn().mockImplementation(() => {
      deleteCalls += 1;
      if (deleteCalls === 1) return Promise.reject(orgError(4701, '删除租户失败'));
      return Promise.resolve(undefined);
    });
    const listTenants = vi.fn().mockResolvedValue([
      { id: 't-a', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
    ]);
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants, deleteTenant },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteCalls).toBe(1));
    // 失败路：弹窗保持打开，busy 经 finally 复位——确认钮恢复可点（重试入口）
    await waitFor(() => {
      const btn = screen.getByRole('button', { name: '确认删除' }) as HTMLButtonElement;
      expect(btn.disabled).toBe(false);
    });
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteCalls).toBe(2));
    // 第二笔成功：弹窗关闭
    await waitFor(() => expect(screen.getByText(/当前版本不支持恢复/)).not.toBeVisible());
  });

  it('无 tenant:manage 码：行操作列不渲染（只读形态）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: false, tenantPerms: [] }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: { listTenants: vi.fn().mockResolvedValue([{ id: 't-a', name: '租户甲', status: 1, archivedAt: null }]) },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '改名' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '删除' })).not.toBeInTheDocument();
  });
});

describe('TenantsPage 停用/状态列（8b35c60 契约接入）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  it('状态三态列：启用/停用/已删除（软删行操作钮隐藏——恢复 V1 无端点）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-1', name: '启用租户', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
          { id: 't-2', name: '停用租户', createdAt: '2026-12-19T08:00:00Z', status: 0, archivedAt: null },
          { id: 't-3', name: '软删租户', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: '2026-12-20T08:00:00Z' },
        ]),
      },
    });
    await waitFor(() => expect(screen.getByText('启用租户')).toBeInTheDocument());
    // 「停用」双命中（状态 tag + 停用行操作钮）→ 计数版；已删除仅 tag 单命中
    expect(screen.getAllByText('停用').length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText('已删除')).toBeInTheDocument();
    // 软删行操作钮整体隐藏（恢复 V1 无端点——不提供误导入口）
    expect(screen.queryByTestId('tenant-rename-t-3')).not.toBeInTheDocument();
    // 在用行操作钮在
    expect(screen.getByTestId('tenant-rename-t-1')).toBeInTheDocument();
  });

  it('停用/恢复钮数据驱动：停用行显「恢复」，点钮 PATCH {enabled:true}', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const patchTenant = vi.fn().mockResolvedValue({});
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-2', name: '停用租户', createdAt: '2026-12-19T08:00:00Z', status: 0, archivedAt: null },
        ]),
        patchTenant,
      },
    });
    await waitFor(() => expect(screen.getByText('停用租户')).toBeInTheDocument());
    // 停用行钮文案=恢复（数据驱动）
    expect(screen.getByRole('button', { name: '恢复' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '恢复' }));
    await waitFor(() => expect(patchTenant).toHaveBeenCalledWith('t-2', { enabled: true }));
    await waitFor(() => expect(screen.getAllByText(/已恢复启用/).length).toBeGreaterThan(0));
  });
});

describe('TenantsPage default 行守卫与兜底文案（批③ 4706/4707）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  it('default 行三写入口守卫：改名/停用/删除钮置灰，删除点击不弹确认框', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const patchTenant = vi.fn();
    const deleteTenant = vi.fn();
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-def', name: 'default', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
        ]),
        patchTenant,
        deleteTenant,
      },
    });
    await waitFor(() => expect(screen.getByTestId('tenant-rename-t-def')).toBeInTheDocument());
    // 改名置灰（PM 增补：改名会移保护锚——前后端同拒）
    expect(screen.getByTestId('tenant-rename-t-def')).toBeDisabled();
    // 停用置灰（4706 BUILTIN_TENANT_PROTECTED 前端同拒；恢复形态另证）
    expect(screen.getByRole('button', { name: '停用' })).toBeDisabled();
    // 软删 confirm 入口拦截：钮置灰且点击不弹确认框（不弹窗语义）
    const removeBtn = screen.getByRole('button', { name: '删除' });
    expect(removeBtn).toBeDisabled();
    await userEvent.click(removeBtn);
    expect(screen.queryByText('确认删除')).not.toBeInTheDocument();
    expect(screen.queryByText(/当前版本不支持恢复/)).not.toBeInTheDocument();
    expect(patchTenant).not.toHaveBeenCalled();
    expect(deleteTenant).not.toHaveBeenCalled();
  });

  it('default 行停用态：恢复钮不置灰（enabled:true 不在拒面，保持可用）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const patchTenant = vi.fn().mockResolvedValue({});
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-def', name: 'default', createdAt: '2026-12-19T08:00:00Z', status: 0, archivedAt: null },
        ]),
        patchTenant,
      },
    });
    await waitFor(() => expect(screen.getByTestId('tenant-rename-t-def')).toBeInTheDocument());
    const restoreBtn = screen.getByRole('button', { name: '恢复' });
    expect(restoreBtn).not.toBeDisabled();
    await userEvent.click(restoreBtn);
    await waitFor(() => expect(patchTenant).toHaveBeenCalledWith('t-def', { enabled: true }));
  });

  it('停用 4706 兜底文案透出（陈数据竞态：本地行非 default、服务端已改名 default 拒绝）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const patchTenant = vi
      .fn()
      .mockRejectedValue(orgError(4706, '内置 default 租户不可停用'));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-1', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
        ]),
        patchTenant,
      },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '停用' }));
    // 服务端拒绝按 message 原样透出（4706 兜底）
    await waitFor(() => expect(screen.getAllByText('内置 default 租户不可停用').length).toBeGreaterThan(0));
  });

  it('删除 4707 兜底文案透出（重复删除竞态）', async () => {
    await setupMe(makeMeFixture({ isPlatformAdmin: true }));
    const deleteTenant = vi
      .fn()
      .mockRejectedValue(orgError(4707, '租户已删除，不可重复删除'));
    renderPage(<TenantsPage />, {
      path: '/platform/tenants',
      route: '/platform/tenants',
      client: {
        listTenants: vi.fn().mockResolvedValue([
          { id: 't-1', name: '租户甲', createdAt: '2026-12-19T08:00:00Z', status: 1, archivedAt: null },
        ]),
        deleteTenant,
      },
    });
    await waitFor(() => expect(screen.getByText('租户甲')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '删除' }));
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    // 服务端拒绝按 message 原样透出（4707 兜底）
    await waitFor(() => expect(screen.getAllByText('租户已删除，不可重复删除').length).toBeGreaterThan(0));
  });
});
