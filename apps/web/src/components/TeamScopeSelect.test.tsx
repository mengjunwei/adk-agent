// TeamScopeSelect（GLOBALVIEW 过渡兜底）测试：单团队隐藏 / 多团队切换 / 多租户标签。
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { TeamScopeSelect } from '@/components/TeamScopeSelect';
import { makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';
import type { Me } from '@/test/tenantTeamTestHarness';

const PERMS = ['skill:read'];

function makeMultiMe(): Me {
  const base = makeMeFixture({ teamPerms: PERMS });
  return {
    ...base,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
      { id: 't-2', name: '租户二', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [] },
    ],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
      { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: [...PERMS] },
    ],
  };
}

describe('TeamScopeSelect（ContextSwitcher 退役后的团队域页头兜底）', () => {
  beforeEach(() => {
    resetMe();
    localStorage.clear();
  });

  it('单团队：不渲染（零负担）', async () => {
    await setupMe(makeMeFixture({ teamPerms: PERMS }));
    render(<TeamScopeSelect />);
    expect(screen.queryByTestId('team-scope-select')).not.toBeInTheDocument();
  });

  it('多团队：渲染于页头且默认当前团队，切换即 setTeam 生效（localStorage 持久化跟随）', async () => {
    await setupMe(makeMultiMe());
    render(<TeamScopeSelect />);
    const sel = screen.getByTestId('team-scope-select');
    expect(sel).toBeInTheDocument();
    // 默认值=当前团队（meStore 归一=首团队）
    expect(screen.getByText('租户一 / 团队一', { selector: '.ant-select-selection-item' })).toBeInTheDocument();
    // 切换 → setTeam 写入 store（selection-item 换档；aria 双命中教训——testid 作用域开下拉）
    fireEvent.mouseDown(sel.querySelector('.ant-select-selector')!);
    const opt = await screen.findByText(
      '租户二 / 团队二',
      { selector: '.ant-select-item-option-content' },
      { timeout: 3000 },
    );
    fireEvent.click(opt.closest('.ant-select-item-option') ?? opt);
    expect(
      await screen.findByText('租户二 / 团队二', { selector: '.ant-select-selection-item' }, { timeout: 3000 }),
    ).toBeInTheDocument();
    const ctx = JSON.parse(localStorage.getItem('adk.orgCtx') ?? '{}') as { teamId?: string };
    expect(ctx.teamId).toBe('tm-2');
  });
});
