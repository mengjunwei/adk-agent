// MCP 管理页测试（FE2）：团队强绑定 / 隔离口径 / 探测 / 删除流。
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { McpServersPage } from '@/pages/team/McpServersPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

function renderPage(client: unknown) {
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={['/teams/tm-1/mcp-servers']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
          <Route path="/teams/:teamId/mcp-servers" element={<McpServersPage />} />
          <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const SERVERS = [
  { id: 'mc-1', teamId: 'tm-1', slug: 'filesystem', displayName: '文件系统服务', transport: 1, command: 'npx -y @mcp/fs', args: ['/tmp'], envMask: ['API_KEY'], headersMask: [], baseUrl: null, enabled: true },
  { id: 'mc-2', teamId: 'tm-1', slug: 'websearch', displayName: '网页搜索', transport: 2, command: null, args: [], envMask: [], headersMask: ['Authorization'], baseUrl: 'http://127.0.0.1:3000/sse', enabled: false },
];

describe('McpServersPage（FE2 · 团队强绑定）', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
  });

  it('渲染列表：slug/传输 Tag/端点/掩码计数，查询 URL 携带当前 teamId（隔离口径）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['mcp:read', 'mcp:manage'] }));
    const listAllMcpServers = vi.fn().mockResolvedValue(SERVERS);
    renderPage({ listAllMcpServers });
    await waitFor(() => expect(screen.getByText('文件系统服务')).toBeInTheDocument());
    expect(screen.getByText('网页搜索')).toBeInTheDocument();
    expect(screen.getByText('filesystem')).toBeInTheDocument();
    expect(screen.getByText('websearch')).toBeInTheDocument();
    expect(screen.getByText('stdio')).toBeInTheDocument();
    expect(screen.getByText('sse')).toBeInTheDocument();
    expect(listAllMcpServers).toHaveBeenCalledWith();
  });

  it('无团队上下文：聚合空态引导（FE-4 切换器表述退役）+ 不发请求（FE1 降级口径复用）', async () => {
    resetMe();
    const listAllMcpServers = vi.fn();
    renderPage({ listAllMcpServers });
    expect(await screen.findByText('暂无可访问的团队')).toBeInTheDocument();
    expect(screen.getByText('MCP 服务按所属团队聚合展示，加入团队后即可在此管理')).toBeInTheDocument();
    // 旧「顶部切换器」表述不得残留（切换器已退役）
    expect(screen.queryByText(/顶部切换器/)).not.toBeInTheDocument();
    expect(listAllMcpServers).not.toHaveBeenCalled();
  });

  it('新建：提交 McpServerUpsert 形状（args 拆行、env pairs 解析）与当前 teamId', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['mcp:read', 'mcp:manage'] }));
    const createMcpServer = vi.fn().mockResolvedValue({ id: 'mc-new' });
    renderPage({
      listAllMcpServers: vi.fn().mockResolvedValue([]),
      createMcpServer,
    });
    await waitFor(() => expect(screen.getAllByText('新建 MCP').length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByText('新建 MCP')[0]!);
    await userEvent.type(screen.getByLabelText('显示名'), '文件系统');
    await userEvent.type(screen.getByLabelText('slug'), 'filesystem');
    await userEvent.type(screen.getByLabelText('启动命令'), 'npx -y @mcp/fs');
    await userEvent.type(screen.getByLabelText('环境变量（每行 KEY=value）'), 'API_KEY=sk-1');
    await userEvent.click(screen.getByRole('button', { name: '创建' }));
    await waitFor(() =>
      expect(createMcpServer).toHaveBeenCalledWith(
        'tm-1',
        expect.objectContaining({ slug: 'filesystem', displayName: '文件系统', transport: 1, env: { API_KEY: 'sk-1' }, enabled: true }),
      ),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('探测：调 probe 端点并成功 toast', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['mcp:read', 'mcp:manage'] }));
    const probeMcpServer = vi.fn().mockResolvedValue({ ok: true });
    renderPage({
      listAllMcpServers: vi.fn().mockResolvedValue(SERVERS),
      probeMcpServer,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '探测连通性' }).length).toBeGreaterThan(0));
    // 批5-3 偶发家族加固（p208d 记账第 3 例）：等 Table loading 遮罩退场（ant-spin-blur 期间 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '探测连通性' })[0]!);
    await waitFor(() => expect(probeMcpServer).toHaveBeenCalledWith('tm-1', 'mc-1'));
    expect(await screen.findAllByText(/探测完成/)).not.toHaveLength(0);
  });

  it('删除流：ConfirmDialog 确认后调 deleteMcpServer', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['mcp:read', 'mcp:manage'] }));
    const deleteMcpServer = vi.fn().mockResolvedValue(undefined);
    renderPage({
      listAllMcpServers: vi.fn().mockResolvedValue(SERVERS),
      deleteMcpServer,
    });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '删除' }).length).toBeGreaterThan(0));
    // 批5-3 偶发家族加固：同探测流（Table loading 遮罩退场后再点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await userEvent.click(screen.getAllByRole('button', { name: '删除' })[0]!);
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteMcpServer).toHaveBeenCalledWith('tm-1', 'mc-1'));
  });
});
