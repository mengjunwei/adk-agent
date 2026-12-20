// 审计日志页测试：派生列表渲染 / operation 过滤（重拉带参）/ 游标加载更多 /
// 本地关键词模糊 / feature 未装配 404 降级空态。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AuditLogsPage } from '@/pages/tenant/AuditLogsPage';
import { makeMeFixture, makeMultiTeamMe, makeMultiTenantMe, renderPage, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/audit-logs', route: '/tenants/t-1/audit-logs' };

const ROWS = [
  { id: 'a-1', createdAt: '2026-12-16T01:00:00Z', userId: 'u-1', operation: 'tool.call', resourceType: 'tool', resourceId: 'tl-1', detail: { status: 200, trace_id: "7edd" }, ip: "127.0.0.1" },
  { id: 'a-2', createdAt: '2026-12-16T00:30:00Z', userId: null, operation: 'governance.freeze', resourceType: 'session', resourceId: 's-9', detail: null, ip: '' },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('AuditLogsPage（三缺页 UI · 审计日志）', () => {
  it('渲染审计列表：时间/操作/资源/用户/详情/IP', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    const listAuditLogs = vi.fn().mockResolvedValue(ROWS);
    renderPage(<AuditLogsPage />, { ...PARAMS, client: { listAuditLogs } });
    await waitFor(() => expect(screen.getByText('tool.call')).toBeInTheDocument());
    expect(screen.getByText('governance.freeze')).toBeInTheDocument();
    expect(screen.getByText('{"status":200,"trace_id":"7edd"}')).toBeInTheDocument();
    expect(screen.getByText('系统')).toBeInTheDocument(); // userId null → 系统
    // 缺省调用：limit=50 无过滤
    expect(listAuditLogs).toHaveBeenCalledWith('t-1', { operation: undefined, limit: 200 });
  });

  it('operation 过滤：输入即带参重拉（游标重置）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    const listAuditLogs = vi.fn().mockResolvedValue(ROWS);
    renderPage(<AuditLogsPage />, { ...PARAMS, client: { listAuditLogs } });
    await waitFor(() => expect(screen.getByText('tool.call')).toBeInTheDocument());
    const input = screen.getByPlaceholderText('按操作精确过滤（如 tool.call）') as HTMLInputElement;
    await userEvent.type(input, 'tool');
    await waitFor(() =>
      expect(listAuditLogs).toHaveBeenCalledWith('t-1', { operation: 'tool', limit: 200 }),
    );
  });

  it('统一分页（owner 终验裁定）：无「加载更多」钮，后端上限内全量进客户端 Pager', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    const full = Array.from({ length: 50 }, (_, i) => ({
      id: `a-${i}`,
      createdAt: `2026-12-16T00:00:${String(i % 60).padStart(2, '0')}.${String(i).padStart(3, '0')}Z`,
      userId: null,
      operation: `op.${i}`,
      resourceType: 't',
      resourceId: null,
      detail: null,
      ip: '',
    }));
    const listAuditLogs = vi.fn().mockResolvedValue(full);
    renderPage(<AuditLogsPage />, { ...PARAMS, client: { listAuditLogs } });
    await waitFor(() => expect(screen.getByText('op.0')).toBeInTheDocument());
    // 两套分页并存已移除：任何态都不出现「加载更多」
    expect(screen.queryByText('加载更多')).toBeNull();
    // 客户端 Pager 在（与其他管理页同款页码分页）
    expect(document.querySelector('.ant-pagination')).not.toBeNull();
    // 拉满上限语义：limit=200
    expect(listAuditLogs).toHaveBeenCalledWith('t-1', { operation: undefined, limit: 200 });
  });

  it('未满页：同样无加载更多按钮', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    renderPage(<AuditLogsPage />, {
      ...PARAMS,
      client: { listAuditLogs: vi.fn().mockResolvedValue(ROWS) },
    });
    await waitFor(() => expect(screen.getByText('tool.call')).toBeInTheDocument());
    expect(screen.queryByText('加载更多')).toBeNull();
  });

  it('本地关键词模糊：命中详情/IP 即过滤', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    renderPage(<AuditLogsPage />, {
      ...PARAMS,
      client: { listAuditLogs: vi.fn().mockResolvedValue(ROWS) },
    });
    await waitFor(() => expect(screen.getByText('tool.call')).toBeInTheDocument());
    const input = screen.getByPlaceholderText('搜索操作、资源、详情或 IP…') as HTMLInputElement;
    await userEvent.type(input, '7edd'); // detail stringify 后命中（对象 JsonValue 模糊链）
    expect(screen.getByText('tool.call')).toBeInTheDocument();
    expect(screen.queryByText('governance.freeze')).toBeNull();
  });

  it('feature 未装配（404）：降级空态提示而非错误横幅', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'audit:read'] }));
    renderPage(<AuditLogsPage />, {
      ...PARAMS,
      client: { listAuditLogs: vi.fn().mockRejectedValue(new Error('资源不存在（404）')) },
    });
    expect(await screen.findByText('本节点未开启审计检索')).toBeInTheDocument();
    expect(screen.getByText(/audit feature 未装配/)).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
describe('AuditLogsPage 团队归属列三档（E 件归属标注②）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  const row = (id: string, teamId: string | null) => ({
    id,
    createdAt: '2026-12-20T10:00:00Z',
    teamId,
    userId: 'u-9',
    operation: 'session.create',
    resourceType: 'session',
    resourceId: 'sess-1',
    detail: { status: 200 },
    ip: '127.0.0.1',
  });

  const clientOf = (rows: ReturnType<typeof row>[]) => ({ listAuditLogs: vi.fn().mockResolvedValue(rows) });

  it('档① 多租户+多团队：团队列+租户列都在，行内 teamId join 取名', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['audit:read'] }));
    renderPage(<AuditLogsPage />, { ...PARAMS, client: clientOf([row('a-1', 'tm-1'), row('a-2', 'tm-2')]) });
    await waitFor(() => expect(screen.getAllByText('session.create').length).toBeGreaterThan(0));
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('团队一')).toBeInTheDocument();
    expect(screen.getByText('租户二')).toBeInTheDocument();
  });

  it('档② 单租户+多团队：仅团队列（租户列隐）', async () => {
    await setupMe(makeMultiTeamMe({ tenantPerms: ['audit:read'] }));
    renderPage(<AuditLogsPage />, { ...PARAMS, client: clientOf([row('a-1', 'tm-2')]) });
    await waitFor(() => expect(screen.getAllByText('session.create').length).toBeGreaterThan(0));
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
    expect(screen.getByText('团队二')).toBeInTheDocument();
  });

  it('档③ 单租户+单团队：双列都隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['audit:read'] }));
    renderPage(<AuditLogsPage />, { ...PARAMS, client: clientOf([row('a-1', 'tm-1')]) });
    await waitFor(() => expect(screen.getAllByText('session.create').length).toBeGreaterThan(0));
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('租户级/平台级行 teamId null：列显 — 不误显团队名', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['audit:read'] }));
    renderPage(<AuditLogsPage />, { ...PARAMS, client: clientOf([row('a-9', null)]) });
    await waitFor(() => expect(screen.getAllByText('session.create').length).toBeGreaterThan(0));
    expect(screen.queryByText('团队一')).not.toBeInTheDocument();
    expect(screen.queryByText('租户二')).not.toBeInTheDocument();
  });
});
