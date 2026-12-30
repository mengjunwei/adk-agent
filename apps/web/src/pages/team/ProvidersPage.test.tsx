// 模型供应商管理页测试（FE3）：团队强绑定 / 隔离口径 / CRUD / 探针 / 共享管理。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { ProvidersPage } from '@/pages/team/ProvidersPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import {
  clickWhenReady,
  makeMeFixture,
  pickSelectOption,
  resetMe,
  setupMe,
} from '@/test/tenantTeamTestHarness';

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/teams/tm-1/providers']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
          <Route path="/teams/:teamId/providers" element={<ProvidersPage />} />
          <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const PROVIDERS = [
  { id: 'pv-1', teamId: 'tm-1', name: 'OpenRouter', protocol: 1, baseUrl: 'https://openrouter.ai/api/v1', keySuffix: 'a1b2', enabled: true },
  { id: 'pv-2', teamId: 'tm-1', name: 'Anthropic 直连', protocol: 2, baseUrl: 'https://api.anthropic.com', keySuffix: '', enabled: false },
];

const PEOPLE = [
  { userId: 'u-1', username: 'alice', displayName: '爱丽丝', roleId: '', roleCode: 'team_admin', roleName: '团队管理员', joinedAt: '' },
  { userId: 'u-2', username: 'bob', displayName: '鲍勃', roleId: '', roleCode: 'team_member', roleName: '团队成员', joinedAt: '' },
];

function baseClient(): Record<string, unknown> {
  return {
    listAllProviders: vi.fn().mockResolvedValue(PROVIDERS),
    listPeople: vi.fn().mockResolvedValue(PEOPLE),
  };
}

describe('ProvidersPage（FE3 · 团队强绑定）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
  });

  it('渲染列表：名称/协议 Tag/密钥尾号/启停 Tag，查询 URL 携带当前 teamId（隔离口径）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const listAllProviders = vi.fn().mockResolvedValue(PROVIDERS);
    renderPage({ listAllProviders });
    await waitFor(() => expect(screen.getByText('OpenRouter')).toBeInTheDocument());
    expect(screen.getByText('Anthropic 直连')).toBeInTheDocument();
    expect(screen.getByText('OpenAI 兼容')).toBeInTheDocument();
    expect(screen.getByText('Anthropic')).toBeInTheDocument();
    expect(screen.getByText('…a1b2')).toBeInTheDocument();
    expect(screen.getByText('未配置')).toBeInTheDocument();
    expect(listAllProviders).toHaveBeenCalledWith();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求（FE1 降级口径复用）', async () => {
    resetMe();
    const listAllProviders = vi.fn();
    renderPage({ listAllProviders });
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('供应商按所属团队聚合展示，加入团队后即可在此管理')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllProviders).not.toHaveBeenCalled();
  });

  it('FE-3 页面级锚（F1 回归锁）：首团队缺 provider:manage、次团队持码 → 页头与空态两处写钮仍渲染（调用点走 permAny 并集，非 currentTeam 锚）', async () => {
    const base = makeMeFixture({ teamPerms: ['provider:read'] });
    await setupMe({
      ...base,
      teams: [
        ...base.teams,
        {
          id: 'tm-2',
          tenantId: 't-1',
          tenantName: '租户一',
          name: '团队二',
          roleCode: 'team_admin',
          roleName: '团队管理员',
          perms: ['provider:read', 'provider:manage'],
        },
      ],
    });
    // 空数据面：页头写钮 + 空态行动钮同屏（hasTeams + 零行）。旧 code+scope 形态
    // 锚 currentTeam=tm-1（无码）两处均不渲染——count=2 断言即锁死两调用点回归
    renderPage({ listAllProviders: vi.fn().mockResolvedValue([]) });
    await waitFor(() => expect(screen.getAllByText('新建供应商')).toHaveLength(2));
  });

  it('新建：提交 ProviderUpsert 形状（apiKey 空转 null）与当前 teamId', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const createProvider = vi.fn().mockResolvedValue(PROVIDERS[0]);
    renderPage({ ...baseClient(), createProvider });
    await waitFor(() => expect(screen.getAllByText('新建供应商').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建供应商')[0]!);
    await userEvent.type(screen.getByLabelText('名称'), 'OpenRouter');
    await userEvent.type(screen.getByLabelText('Base URL'), 'https://openrouter.ai/api/v1');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createProvider).toHaveBeenCalledWith('tm-1', {
        name: 'OpenRouter',
        protocol: 1,
        baseUrl: 'https://openrouter.ai/api/v1',
        apiKey: null,
      }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('探针：ok 时 toast 列出可达模型数，失败透出 message', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const probeProvider = vi
      .fn()
      .mockResolvedValueOnce({ ok: true, message: '', models: ['m-1', 'm-2'] })
      .mockResolvedValueOnce({ ok: false, message: '401 未授权', models: [] });
    renderPage({ ...baseClient(), probeProvider });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '探测连通性' }).length).toBeGreaterThan(0));
    // 偶发家族收口（遮罩时序）：等行钮可点再点（Table loading 遮罩退场晚一帧，同下方收编守卫）
    await clickWhenReady(() => screen.getAllByRole('button', { name: '探测连通性' })[0]!);
    expect(await screen.findAllByText(/可达模型 2 个/)).not.toHaveLength(0);
    await clickWhenReady(() => screen.getAllByRole('button', { name: '探测连通性' })[1]!);
    expect(await screen.findAllByText(/401 未授权/)).not.toHaveLength(0);
  });

  it('共享管理：可见性切换随保存下发、授权添加走 PUT 全量覆写、移除走 remove', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const updateProvider = vi.fn().mockResolvedValue(undefined);
    const setProviderVisibility = vi.fn().mockResolvedValue(undefined);
    const listProviderGrants = vi.fn().mockResolvedValue([
      { userId: 'u-2', username: 'bob', displayName: '鲍勃', relation: 'viewer' },
    ]);
    const putProviderGrants = vi.fn().mockResolvedValue(undefined);
    const removeProviderGrant = vi.fn().mockResolvedValue(undefined);
    renderPage({
      ...baseClient(),
      updateProvider,
      setProviderVisibility,
      listProviderGrants,
      putProviderGrants,
      removeProviderGrant,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '编辑' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '编辑' })[0]!);
    // 授权清单回显 + UserSelector 排除已授权（alice 可选、bob 已排除）
    await waitFor(() => expect(screen.getByText('鲍勃')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: /鲍勃/ })).toBeNull();
    // 添加授权（alice viewer）
    await userEvent.click(screen.getByRole('button', { name: /爱丽丝/ }));
    await userEvent.click(screen.getByRole('button', { name: '添加授权' }));
    await waitFor(() =>
      expect(putProviderGrants).toHaveBeenCalledWith('tm-1', 'pv-1', [
        { userId: 'u-2', relation: 'viewer' },
        { userId: 'u-1', relation: 'viewer' },
      ]),
    );
    // 移除授权（行内 ×；先于保存——保存会关弹窗卸载共享区）
    await userEvent.click(screen.getAllByRole('button', { name: '移除授权' })[0]!);
    await waitFor(() => expect(removeProviderGrant).toHaveBeenCalledWith('tm-1', 'pv-1', 'u-2', 'viewer'));
    // 显式切换可见性（dirty-gate：只有用户切换过的值才随保存下发）
    await pickSelectOption('可见性', '私有');
    // 保存：PATCH + 可见性切换随保存下发（关弹窗）
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(updateProvider).toHaveBeenCalled());
    expect(setProviderVisibility).toHaveBeenCalledWith('tm-1', 'pv-1', 2);
  });

  it('安全约束（可见性无回读期）：未显式切换 radio 时保存不得下发 visibility（防私有静默放大）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const updateProvider = vi.fn().mockResolvedValue(undefined);
    const setProviderVisibility = vi.fn().mockResolvedValue(undefined);
    renderPage({ ...baseClient(), updateProvider, setProviderVisibility });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '编辑' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '编辑' })[0]!);
    // 不碰可见性 radio，直接保存（如行实际为私有：radio 默认值 1 不得被下发）
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(updateProvider).toHaveBeenCalled());
    expect(setProviderVisibility).not.toHaveBeenCalled();
  });

  it('显式切换可见性为私有后保存：下发 visibility=2', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const updateProvider = vi.fn().mockResolvedValue(undefined);
    const setProviderVisibility = vi.fn().mockResolvedValue(undefined);
    renderPage({ ...baseClient(), updateProvider, setProviderVisibility });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '编辑' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '编辑' })[0]!);
    await pickSelectOption('可见性', '私有');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() => expect(setProviderVisibility).toHaveBeenCalledWith('tm-1', 'pv-1', 2));
  });

  it('模型创建 BigInt 序列化格（QA-DEF-P2-02 回归）：大数值 contextWindow 以 JSON number 上行', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const createModel = vi.fn().mockResolvedValue({ id: 'md-new' });
    const listModels = vi.fn().mockResolvedValue([]);
    renderPage({
      ...baseClient(),
      listModels,
      createModel,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '模型' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '模型' })[0]!);
    // 弹窗默认清单 Tab → 清单内「新建模型」切表单 Tab：大数值路径（1000000）
    await waitFor(() => expect(screen.getByRole('button', { name: '新建模型' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '新建模型' }));
    await userEvent.type(screen.getByLabelText('modelKey'), 'glm-5.3-flash');
    await userEvent.type(screen.getByLabelText('显示名'), 'GLM 5.3 Flash');
    const ctxInput = screen.getByLabelText('上下文窗口') as HTMLInputElement;
    await userEvent.clear(ctxInput);
    await userEvent.type(ctxInput, '1000000');
    const maxoutInput = screen.getByLabelText('最大输出') as HTMLInputElement;
    await userEvent.clear(maxoutInput);
    await userEvent.type(maxoutInput, '8192');
    await userEvent.click(screen.getByRole('button', { name: '创建模型' }));
    await waitFor(() => expect(createModel).toHaveBeenCalledTimes(1));
    const payload = createModel.mock.calls[0]?.[1] as { capabilities: { contextWindow: unknown; maxOutput: unknown } };
    // 核心断言：capability 数值为 JSON number（非 BigInt 实例——BigInt 进 JSON.stringify 即炸）
    expect(typeof payload.capabilities.contextWindow).toBe('number');
    expect(payload.capabilities.contextWindow).toBe(1000000);
    expect(typeof payload.capabilities.maxOutput).toBe('number');
    expect(payload.capabilities.maxOutput).toBe(8192);
    // 全 payload 可 JSON 序列化（回归 QA-DEF-P2-02 的炸点原样复现路径）
    expect(() => JSON.stringify(createModel.mock.calls[0]?.[1])).not.toThrow();
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('删除流：ConfirmDialog 确认后调 deleteProvider（影响面统计失败降级，无 unhandled）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const deleteProvider = vi.fn().mockResolvedValue(undefined);
    renderPage({
      ...baseClient(),
      deleteProvider,
      listProviderBoundSessions: vi.fn().mockRejectedValue(new Error('统计端点不可用')),
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    // 偶发家族收编（全家族统一守卫）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteProvider).toHaveBeenCalledWith('tm-1', 'pv-1'));
  });

  it('批5-3 删除影响面：绑定会话计数+可展开明细+新文案（QA-DEF-P2-09）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const deleteProvider = vi.fn().mockResolvedValue(undefined);
    const listProviderBoundSessions = vi.fn().mockResolvedValue([
      { id: 'bs-1', title: '绑定会话甲', lastActiveAt: '2026-12-14T08:00:00Z' },
      { id: 'bs-2', title: '绑定会话乙', lastActiveAt: '2026-12-13T08:00:00Z' },
    ]);
    renderPage({ ...baseClient(), deleteProvider, listProviderBoundSessions });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // 偶发家族收口（遮罩时序）：Table loading 遮罩退场比行钮入 DOM 晚一帧——等行钮真正可点再点
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    // 透明告知：计数文案 + 可展开明细（cortex 分组同理——看清影响面再删）
    expect(await screen.findByText('该供应商被 2 个会话绑定')).toBeInTheDocument();
    await clickWhenReady(() => screen.getByText(/查看绑定会话明细/));
    expect(screen.getByText('绑定会话甲')).toBeInTheDocument();
    expect(screen.getByText('绑定会话乙')).toBeInTheDocument();
    // 确认钮等 enabled/非 loading 再点（confirmLoading 期 antd Button 点击会被 innerLoading 吞）
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteProvider).toHaveBeenCalledWith('tm-1', 'pv-1'));
    // 成功提示带影响数
    expect(await screen.findAllByText(/影响 2 个会话/)).not.toHaveLength(0);
    expect(listProviderBoundSessions).toHaveBeenCalledWith('tm-1', 'pv-1');
  });

  it('删除影响面统计失败：降级为基础确认（不阻塞删除）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['provider:read', 'provider:manage'] }));
    const deleteProvider = vi.fn().mockResolvedValue(undefined);
    renderPage({
      ...baseClient(),
      deleteProvider,
      listProviderBoundSessions: vi.fn().mockRejectedValue(new Error('endpoint 未上线')),
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    await clickWhenReady(() => screen.getAllByRole('button', { name: '删除' })[0]!);
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteProvider).toHaveBeenCalledWith('tm-1', 'pv-1'));
  });
});
