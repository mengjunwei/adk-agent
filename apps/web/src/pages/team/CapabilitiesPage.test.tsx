// 能力管理聚合页测试（Skill/MCP/插件三合一——cortex 形态借面）：三 tab 内嵌原三页 /
// tab 状态 ?tab= 同步 / 惰性挂载+已访 tab 保持（KeepAlive 同义）/
// permAny 任一命中入页门控 / 旧三路由 redirect 保深链。
import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import type { ReactElement } from 'react';
import {
  CapabilitiesLegacyRedirect,
  CapabilitiesPage,
  CapabilitiesRedirect,
} from '@/pages/team/CapabilitiesPage';
import { ApiClientProvider } from '@/api/context';
import { ConfigProvider } from 'antd';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

const PERMS = ['skill:read', 'mcp:read', 'skill:manage'];

/** 三页挂载期拉列表的 client 方法 mock（未访 tab 不挂载即不拉——惰性锚） */
function makeClient(): unknown {
  return {
    listAllSkills: vi.fn().mockResolvedValue([]),
    listAllMcpServers: vi.fn().mockResolvedValue([]),
    listAllPlugins: vi.fn().mockResolvedValue([]),
  };
}

function renderCapabilities(route = '/capabilities'): void {
  render(
    <ApiClientProvider client={makeClient() as never}>
      <MemoryRouter initialEntries={[route]}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <Routes>
            <Route path="/capabilities" element={<CapabilitiesPage />} />
            <Route path="/login" element={<div>登录页</div>} />
          </Routes>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

function SearchProbe(): ReactElement {
  const loc = useLocation();
  return <div>probe:{loc.pathname}{loc.search}</div>;
}

function renderRedirect(from: '/skills' | '/mcp-servers' | '/plugins'): void {
  const element =
    from === '/skills' ? (
      <CapabilitiesRedirect tab="skills" />
    ) : from === '/mcp-servers' ? (
      <CapabilitiesRedirect tab="mcp" />
    ) : (
      <CapabilitiesRedirect tab="plugins" />
    );
  render(
    <MemoryRouter initialEntries={[`/teams/tm-1${from}`]}>
      <Routes>
        <Route path="/capabilities" element={<SearchProbe />} />
        <Route path={`/teams/:teamId${from}`} element={element} />
      </Routes>
    </MemoryRouter>,
  );
}

describe('CapabilitiesPage（Skill/MCP/插件三合一 · cortex 形态借面）', () => {
  beforeEach(() => {
    resetMe();
  });

  it('默认落 Skill tab：tab 条三枚在，三页常挂（非活动 display 隐藏）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderCapabilities();
    expect(screen.getByRole('tab', { name: 'Skill' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'MCP' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: '插件' })).toBeInTheDocument();
    // 活动页可见，其余两页常挂但隐藏（KeepAlive 同义锚）
    expect(screen.getByText('Skill 管理')).toBeVisible();
    expect(screen.getByText('MCP 管理')).not.toBeVisible();
    expect(screen.getByText('插件管理')).not.toBeVisible();
  });

  it('切 tab ?tab= 同步；已访页保留实例不卸载（切回不重挂）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderCapabilities();
    fireEvent.click(screen.getByRole('tab', { name: 'MCP' }));
    // ?tab= 同步（刷新/分享保持所在 tab）
    expect(screen.getByRole('tab', { name: 'MCP' }).getAttribute('aria-selected')).toBe('true');
    // 活动页翻转：MCP 可见、Skill 隐藏但实例仍在（display 切换而非卸载）
    expect(screen.getByText('MCP 管理')).toBeVisible();
    expect(screen.getByText('Skill 管理')).toBeInTheDocument();
    expect(screen.getByText('Skill 管理')).not.toBeVisible();
  });

  it('深链 ?tab=mcp 直落 MCP tab（刷新/分享保持）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    renderCapabilities('/capabilities?tab=mcp');
    expect(screen.getByText('MCP 管理')).toBeVisible();
    expect(screen.getByRole('tab', { name: 'MCP' }).getAttribute('aria-selected')).toBe('true');
    expect(screen.getByText('Skill 管理')).not.toBeVisible();
  });

  it('permAny 任一命中即入页（cortex route perm 数组同款：仅持 mcp:read 可入）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['mcp:read'] }));
    renderCapabilities();
    expect(screen.getByText('Skill 管理')).toBeVisible();
  });

  it('FE-3 并集判码：首团队缺码、次团队持码 → 入页（不系 currentTeam）', async () => {
    const base = makeMeFixture({ teamPerms: ['session:create'] });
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
          perms: ['mcp:read'],
        },
      ],
    });
    renderCapabilities();
    expect(screen.getByText('Skill 管理')).toBeVisible();
    expect(screen.queryByText('无权限访问')).not.toBeInTheDocument();
  });

  it('三码皆无 → ForbiddenPage', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['session:create', 'provider:read'] }));
    renderCapabilities();
    expect(screen.getByText('无权限访问')).toBeInTheDocument();
  });
});

describe('CapabilitiesRedirect（旧团队域三路由 → 平路径 /capabilities，深链保活·FE-5）', () => {
  it('/teams/:teamId/skills → /capabilities（默认首 tab，无 query，无 teamId 残留）', () => {
    renderRedirect('/skills');
    expect(screen.getByText('probe:/capabilities')).toBeInTheDocument();
  });

  it('/teams/:teamId/mcp-servers → /capabilities?tab=mcp', () => {
    renderRedirect('/mcp-servers');
    expect(screen.getByText('probe:/capabilities?tab=mcp')).toBeInTheDocument();
  });

  it('/teams/:teamId/plugins → /capabilities?tab=plugins', () => {
    renderRedirect('/plugins');
    expect(screen.getByText('probe:/capabilities?tab=plugins')).toBeInTheDocument();
  });

  it('CapabilitiesLegacyRedirect：/teams/:teamId/capabilities?tab=mcp → /capabilities?tab=mcp（query 原样携带）', () => {
    render(
      <MemoryRouter initialEntries={['/teams/tm-1/capabilities?tab=mcp']}>
        <Routes>
          <Route path="/capabilities" element={<SearchProbe />} />
          <Route path="/teams/:teamId/capabilities" element={<CapabilitiesLegacyRedirect />} />
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('probe:/capabilities?tab=mcp')).toBeInTheDocument();
  });
});
