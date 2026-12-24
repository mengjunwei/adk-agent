// 规则页测试：双 Tab 渲染 / Shell 规则新建+删除 / 审批规则新建 / 门控。
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RulesPage } from '@/pages/tenant/RulesPage';
import {
  clickWhenReady,
  makeMeFixture,
  makeMultiTenantMe,
  pickSelectOption,
  renderPage,
  resetMe,
  setupMe,
} from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/rules', route: '/tenants/t-1/rules' };

const SHELL = [
  { id: 'sr-1', priority: 100, pattern: 'rm -rf *', action: 0, enabled: true },
  { id: 'sr-2', priority: 200, pattern: 'git *', action: 2, enabled: false },
];
const APPROVAL = [
  { id: 'ar-1', scope: 1, tool: 'shell', prefix: 'sudo', enabled: true },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('RulesPage（三缺页 UI · 规则管理双 Tab）', () => {
  it('双 Tab 渲染：Shell 规则（action Tag/启停 Tag）+ 审批规则（作用域/工具/前缀）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'rules:manage'] }));
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue(SHELL),
        listApprovalRules: vi.fn().mockResolvedValue(APPROVAL),
      },
    });
    // Tab1 默认：Shell 规则
    await waitFor(() => expect(screen.getByText('rm -rf *')).toBeInTheDocument());
    expect(screen.getByText('拒绝')).toBeInTheDocument();
    expect(screen.getByText('git *')).toBeInTheDocument();
    expect(screen.getByText('允许')).toBeInTheDocument();
    expect(screen.getByText('已停用')).toBeInTheDocument();
    // 切 Tab2：审批规则
    await userEvent.click(screen.getByRole('tab', { name: '审批规则' }));
    await waitFor(() => expect(screen.getByText('sudo')).toBeInTheDocument());
    expect(screen.getByText('会话级')).toBeInTheDocument();
    expect(screen.getByText('shell')).toBeInTheDocument();
  });

  it('新建 Shell 规则：提交 createShellRule（priority/pattern/action/enabled）并刷新', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'rules:manage'] }));
    const createShellRule = vi.fn().mockResolvedValue(undefined);
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue(SHELL),
        listApprovalRules: vi.fn().mockResolvedValue([]),
        createShellRule,
      },
    });
    await waitFor(() => expect(screen.getByText('rm -rf *')).toBeInTheDocument());
    await userEvent.click(screen.getAllByRole('button', { name: '新建 Shell 规则' })[0]!);
    // 弹窗预填（priority=100/action=询问/enabled=true）
    const priorityInput = screen.getByLabelText('优先级') as HTMLInputElement;
    expect(priorityInput.value).toBe('100');
    await userEvent.type(screen.getByLabelText('匹配模式'), 'curl *');
    // 动作选「允许」
    await userEvent.click(screen.getByLabelText('动作'));
    await userEvent.click(await screen.findByText('允许', { selector: '.ant-select-item-option-content' }, { timeout: 3000 }));
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createShellRule).toHaveBeenCalledWith('t-1', { priority: 100, pattern: 'curl *', action: 2, enabled: true }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('删除 Shell 规则：确认弹窗后调 deleteShellRule', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'rules:manage'] }));
    const deleteShellRule = vi.fn().mockResolvedValue(undefined);
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue(SHELL),
        listApprovalRules: vi.fn().mockResolvedValue([]),
        deleteShellRule,
      },
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '删除 rm -rf *' })).toBeInTheDocument());
    // 偶发家族收口（遮罩时序）：Table loading 退场比行钮入 DOM 晚一帧（Spin 反相只落 effect），等可点再点
    await clickWhenReady(() => screen.getByRole('button', { name: '删除 rm -rf *' }));
    await waitFor(() => expect(screen.getByRole('button', { name: '确认删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteShellRule).toHaveBeenCalledWith('t-1', 'sr-1'));
    expect(await screen.findAllByText(/已删除/)).not.toHaveLength(0);
  });

  it('新建审批规则：提交 createApprovalRule（scope/tool/prefix/enabled）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'rules:manage'] }));
    const createApprovalRule = vi.fn().mockResolvedValue(undefined);
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue([]),
        listApprovalRules: vi.fn().mockResolvedValue(APPROVAL),
        createApprovalRule,
      },
    });
    await userEvent.click(screen.getByRole('tab', { name: '审批规则' }));
    await waitFor(() => expect(screen.getAllByRole('button', { name: '新建审批规则' }).length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByRole('button', { name: '新建审批规则' })[0]!);
    await userEvent.type(screen.getByLabelText('工具名'), 'shell');
    await userEvent.type(screen.getByLabelText('命令前缀'), 'rm');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createApprovalRule).toHaveBeenCalledWith('t-1', {
        scope: 1,
        tool: 'shell',
        prefix: 'rm',
        enabled: true,
      }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('无 rules:manage：新建/删除入口不渲染（列表照常）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams'] }));
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue(SHELL),
        listApprovalRules: vi.fn().mockResolvedValue([]),
      },
    });
    await waitFor(() => expect(screen.getByText('rm -rf *')).toBeInTheDocument());
    expect(screen.queryByText('新建 Shell 规则')).toBeNull();
    expect(screen.queryByRole('button', { name: '删除 rm -rf *' })).toBeNull();
    // Tab2 同理
    await userEvent.click(screen.getByRole('tab', { name: '审批规则' }));
    await waitFor(() => expect(screen.queryByText('新建审批规则')).toBeNull());
  });

  it('Shell 空态：引导文案 + CTA（Tab 内）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'rules:manage'] }));
    renderPage(<RulesPage />, {
      ...PARAMS,
      client: {
        listShellRules: vi.fn().mockResolvedValue([]),
        listApprovalRules: vi.fn().mockResolvedValue([]),
      },
    });
    await waitFor(() => expect(screen.getByText('暂无 Shell 规则')).toBeInTheDocument());
    const tabPane = within(document.querySelector('#rc-tabs-0-panel-shell') ?? document.body);
    expect(tabPane.getByText(/按优先级匹配 pattern/)).toBeInTheDocument();
  });
});
describe('RulesPage 团队锚列与表单选择器（E 件归属标注④）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  it('团队锚列：全域 NULL 显「全域」、锚定行 join 取名（档① 双列，两 Tab 同构）', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['rules:manage'] }));
    renderPage(<RulesPage />, { ...PARAMS, client: {
      listShellRules: vi.fn().mockResolvedValue([
        { id: 'sr-1', priority: 100, pattern: 'git *', action: 2, teamId: null, enabled: true },
        { id: 'sr-2', priority: 90, pattern: 'rm *', action: 0, teamId: 'tm-2', enabled: true },
      ]),
      listApprovalRules: vi.fn().mockResolvedValue([]),
    } });
    await waitFor(() => expect(screen.getByText('git *')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('全域')).toBeInTheDocument();
    expect(screen.getByText('团队二')).toBeInTheDocument();
    // 审批 Tab 团队锚列同构在
    await userEvent.click(screen.getByRole('tab', { name: '审批规则' }));
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
  });

  it('档③ 单租户+单团队：双列都隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['rules:manage'] }));
    renderPage(<RulesPage />, { ...PARAMS, client: {
      listShellRules: vi.fn().mockResolvedValue([
        { id: 'sr-1', priority: 100, pattern: 'git *', action: 2, teamId: null, enabled: true },
      ]),
      listApprovalRules: vi.fn().mockResolvedValue([]),
    } });
    await waitFor(() => expect(screen.getByText('git *')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('新建 Shell 规则：团队锚选中团队 → 提交体带 teamId', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['rules:manage'] }));
    const createShellRule = vi.fn().mockResolvedValue(undefined);
    renderPage(<RulesPage />, { ...PARAMS, client: {
      listShellRules: vi.fn().mockResolvedValue([]),
      listApprovalRules: vi.fn().mockResolvedValue([]),
      createShellRule,
    } });
    await userEvent.click(screen.getAllByRole('button', { name: '新建 Shell 规则' })[0]!);
    await userEvent.type(screen.getByLabelText('匹配模式'), 'git *');
    await pickSelectOption('团队锚', '团队二');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createShellRule).toHaveBeenCalledWith('t-1', expect.objectContaining({ pattern: 'git *', teamId: 'tm-2' })),
    );
  });

  it('新建 Shell 规则：团队锚留空全域 → 提交体 teamId 可空（undefined）', async () => {
    await setupMe(makeMultiTenantMe({ tenantPerms: ['rules:manage'] }));
    const createShellRule = vi.fn().mockResolvedValue(undefined);
    renderPage(<RulesPage />, { ...PARAMS, client: {
      listShellRules: vi.fn().mockResolvedValue([]),
      listApprovalRules: vi.fn().mockResolvedValue([]),
      createShellRule,
    } });
    await userEvent.click(screen.getAllByRole('button', { name: '新建 Shell 规则' })[0]!);
    await userEvent.type(screen.getByLabelText('匹配模式'), 'sudo *');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createShellRule).toHaveBeenCalledWith('t-1', expect.objectContaining({ pattern: 'sudo *', teamId: undefined })),
    );
  });
});
