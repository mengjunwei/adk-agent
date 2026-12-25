// 压缩包上传前端测试：SkillsPage / PluginsPage 上传对话框交互（multipart 文件选择、
// replace 覆盖参数、冲突 envelope.message 透出与重试、超限/非法格式前端拦截、成功刷新），
// 以及 ApiClient multipart 封装不手设 Content-Type 的底层断言。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { ApiClient, ApiError } from '@/api/client';
import { SkillsPage } from '@/pages/team/SkillsPage';
import { PluginsPage } from '@/pages/team/PluginsPage';
import { ApiClientProvider } from '@/api/context';
import { App as AntdApp, ConfigProvider } from 'antd';
import { FeedbackBinder, resetFeedback } from '@/feedback';
import { tokenStore } from '@/auth/tokenStore';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

const PERMS = ['skill:read', 'skill:manage', 'mcp:manage'];

function renderAt(path: string, client: unknown) {
  const isSkill = path.includes('skills');
  return render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={[path]}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route
                path={isSkill ? '/teams/:teamId/skills' : '/teams/:teamId/plugins'}
                element={isSkill ? <SkillsPage /> : <PluginsPage />}
              />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

function pickFileInDialog(name: string, bytes = new Uint8Array([1, 2, 3])) {
  const file = new File([bytes], name);
  const input = document.querySelector('.ant-modal input[type="file"]') as HTMLInputElement;
  expect(input).not.toBeNull();
  Object.defineProperty(input, 'files', { value: [file] });
  fireEvent.change(input);
  return file;
}

describe('技能/插件压缩包上传前端交互', () => {
  beforeEach(() => {
    resetMe();
    resetFeedback();
    localStorage.clear();
    vi.restoreAllMocks();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('SkillsPage：点击「上传压缩包」→ 选 .zip → replace=false 上传 → 成功 toast 并刷新列表', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const uploadSkillArchive = vi.fn().mockResolvedValue({
      id: 'sk-new',
      teamId: 'tm-1',
      slug: 'pack-skill',
      displayName: 'pack-skill',
      version: null,
      description: 'd',
      tags: [],
      allowedTools: [],
      triggerOnly: false,
      builtin: false,
      enabled: true,
      pluginId: null,
      createdAt: '2026-12-25T00:00:00Z',
      updatedAt: '2026-12-25T00:00:00Z',
    });
    const listAllSkills = vi.fn().mockResolvedValue([]);
    renderAt('/teams/tm-1/skills', { listAllSkills, uploadSkillArchive });
    await userEvent.click(await screen.findByRole('button', { name: '上传压缩包' }));
    expect(screen.getByText('上传技能压缩包')).toBeInTheDocument();
    // 单团队默认预填团队选择器显示
    expect(screen.getAllByLabelText('压缩包所属团队').length).toBeGreaterThan(0);
    pickFileInDialog('my-skill.zip');
    await waitFor(() => expect(screen.getByText('my-skill.zip')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '上传安装' }));
    await waitFor(() => expect(uploadSkillArchive).toHaveBeenCalledTimes(1));
    const [tid, f, opts] = uploadSkillArchive.mock.calls[0] as unknown as [
      string,
      File,
      { replace: boolean },
    ];
    expect(tid).toBe('tm-1');
    expect(f.name).toBe('my-skill.zip');
    expect(opts).toEqual({ replace: false });
    expect(await screen.findByText(/压缩包已安装/)).toBeInTheDocument();
    await waitFor(() => expect(listAllSkills.mock.calls.length).toBeGreaterThanOrEqual(2));
  });

  it('SkillsPage：同名冲突透出后端 message，勾选覆盖安装后以 replace=true 重试成功', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const conflictMsg =
      'slug「dup-skill」在本团队已存在（同名冲突），如需覆盖请勾选覆盖安装（replace=true）';
    const uploadSkillArchive = vi
      .fn()
      .mockRejectedValueOnce(
        new ApiError({ code: 4804, message: conflictMsg, detail: null, traceId: '' }, 409),
      )
      .mockResolvedValueOnce({
        id: 'sk-1',
        teamId: 'tm-1',
        slug: 'dup-skill',
        displayName: 'dup-skill',
        version: null,
        description: 'ok',
        tags: [],
        allowedTools: [],
        triggerOnly: false,
        builtin: false,
        enabled: true,
        pluginId: null,
        createdAt: '',
        updatedAt: '',
      });
    const listAllSkills = vi.fn().mockResolvedValue([]);
    renderAt('/teams/tm-1/skills', { listAllSkills, uploadSkillArchive });
    await userEvent.click(await screen.findByRole('button', { name: '上传压缩包' }));
    pickFileInDialog('dup.tar.gz');
    await waitFor(() => expect(screen.getByText('dup.tar.gz')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '上传安装' }));
    // 后端 envelope.message 直接透出在对话框 Alert 中，弹窗不关闭
    expect(await screen.findByText(conflictMsg)).toBeInTheDocument();
    expect(uploadSkillArchive.mock.calls[0]?.[2]).toEqual({ replace: false });

    // 勾选覆盖安装后重试
    await userEvent.click(screen.getByRole('checkbox', { name: /覆盖安装/ }));
    await userEvent.click(screen.getByRole('button', { name: '上传安装' }));
    await waitFor(() => expect(uploadSkillArchive).toHaveBeenCalledTimes(2));
    expect(uploadSkillArchive.mock.calls[1]?.[2]).toEqual({ replace: true });
    await waitFor(() => expect(screen.queryByText(conflictMsg)).not.toBeInTheDocument());
  });

  it('SkillsPage：缺 SKILL.md 等后端错误原样透出，不调用 alert', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const alertSpy = vi.spyOn(window, 'alert').mockImplementation(() => undefined);
    const uploadSkillArchive = vi.fn().mockRejectedValue(
      new ApiError(
        {
          code: 4803,
          message: '压缩包内缺少 SKILL.md（支持根目录 SKILL.md 或单层目录包裹 SKILL.md）',
          detail: null,
          traceId: '',
        },
        400,
      ),
    );
    renderAt('/teams/tm-1/skills', {
      listAllSkills: vi.fn().mockResolvedValue([]),
      uploadSkillArchive,
    });
    await userEvent.click(await screen.findByRole('button', { name: '上传压缩包' }));
    pickFileInDialog('bad.zip');
    await userEvent.click(screen.getByRole('button', { name: '上传安装' }));
    expect(await screen.findByText(/压缩包内缺少 SKILL\.md/)).toBeInTheDocument();
    expect(alertSpy).not.toHaveBeenCalled();
  });

  it('SkillsPage：.tar.xz 与 >50MB 在前端即友好拦截，不发上传请求', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const uploadSkillArchive = vi.fn();
    renderAt('/teams/tm-1/skills', {
      listAllSkills: vi.fn().mockResolvedValue([]),
      uploadSkillArchive,
    });
    await userEvent.click(await screen.findByRole('button', { name: '上传压缩包' }));
    pickFileInDialog('pkg.tar.xz');
    expect(await screen.findByText(/不支持 \.tar\.xz/)).toBeInTheDocument();

    const big = { name: 'huge.zip', size: 51 * 1024 * 1024 } as File;
    Object.defineProperty(big, 'size', { value: 51 * 1024 * 1024 });
    const input = document.querySelector('.ant-modal input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [big] });
    fireEvent.change(input);
    expect(await screen.findByText(/超过 50MB 上限/)).toBeInTheDocument();
    expect(uploadSkillArchive).not.toHaveBeenCalled();
  });

  it('PluginsPage：上传 zip 插件成功展示技能/MCP 数量摘要并刷新', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    const listPlugins = vi.fn().mockResolvedValue([]);
    const uploadPlugin = vi.fn().mockResolvedValue({
      id: 'pl-9',
      name: 'zip-plug',
      version: '1.0.0',
      displayName: 'zip-plug',
      sourceFormat: 'agent-plugins',
      skillsCount: 2,
      mcpCount: 1,
      hasMcp: true,
      replaced: false,
    });
    renderAt('/teams/tm-1/plugins', { listPlugins, uploadPlugin });
    await userEvent.click(screen.getAllByRole('button', { name: '安装插件' })[0]!);
    expect(screen.getByText('上传插件压缩包')).toBeInTheDocument();
    pickFileInDialog('bundle.zip');
    await waitFor(() => expect(screen.getByText('bundle.zip')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '上传' }));
    await waitFor(() => expect(uploadPlugin).toHaveBeenCalledTimes(1));
    expect(uploadPlugin.mock.calls[0]?.[0]).toBe('tm-1');
    expect(uploadPlugin.mock.calls[0]?.[2]).toEqual({ replace: false });
    expect(await screen.findByText(/已安装 2 个技能、1 个 MCP/)).toBeInTheDocument();
    await waitFor(() => expect(listPlugins.mock.calls.length).toBeGreaterThanOrEqual(2));
  });

  it('ApiClient：uploadSkillArchive / uploadPlugin 用 FormData 且不手设 JSON Content-Type', async () => {
    tokenStore.save('tok-test', 'ref-test');
    const calls: Array<{ url: string; init: RequestInit }> = [];
    const fakeFetch = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
      calls.push({ url: String(url), init: init ?? {} });
      return new Response(
        JSON.stringify({
          code: 0,
          message: 'ok',
          data: {
            id: '1',
            name: 'p',
            displayName: 'p',
            sourceFormat: 'claude',
            skillsCount: 1,
            mcpCount: 1,
            hasMcp: true,
          },
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      );
    });
    const client = new ApiClient({
      baseURL: 'http://127.0.0.1:19999',
      fetchImpl: fakeFetch as unknown as typeof fetch,
    });
    const file = new File([new Uint8Array([80, 75, 3, 4])], 'a.zip');
    await client.uploadSkillArchive('tm-1', file, { replace: true });
    await client.uploadPlugin('tm-1', file, { replace: true });

    expect(calls.length).toBe(2);
    expect(calls[0]?.url).toContain('/api/teams/tm-1/skills/upload?replace=true');
    expect(calls[1]?.url).toContain('/api/teams/tm-1/plugins/upload?replace=true');
    for (const c of calls) {
      expect(c.init.method).toBe('POST');
      expect(c.init.body).toBeInstanceOf(FormData);
      const fd = c.init.body as FormData;
      expect(fd.get('replace')).toBe('true');
      expect((fd.get('file') as File).name).toBe('a.zip');
      const headers = (c.init.headers ?? {}) as Record<string, string>;
      const ctKey = Object.keys(headers).find((k) => k.toLowerCase() === 'content-type');
      expect(ctKey, 'FormData 不应手设 Content-Type，交由浏览器生成 boundary').toBeUndefined();
    }
    tokenStore.clear();
  });
});
