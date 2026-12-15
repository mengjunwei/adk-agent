// RequirePerm 权限守卫 + ContextSwitcher 切换器渲染（A1 Task 5.1）。
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiClientProvider } from '@/api/context';
import { RequirePerm } from '@/auth/RequirePerm';
import { ContextSwitcher } from '@/components/ContextSwitcher';
import { clearMe, fetchMe } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

function meFixture() {
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: ['menu:teams'] },
    ],
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: ['menu:team_members'],
      },
    ],
  };
}

async function setupMe(getMePayload: unknown): Promise<void> {
  tokenStore.save('a', 'r');
  const client = { getMe: vi.fn().mockResolvedValue(getMePayload) } as unknown as ApiClient;
  await fetchMe(client);
}

function withProvider(ui: React.ReactElement): React.ReactElement {
  const client = { httpFetch: vi.fn() } as unknown as ApiClient;
  return <ApiClientProvider client={client}>{ui}</ApiClientProvider>;
}

beforeEach(() => {
  localStorage.clear();
  clearMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('RequirePerm', () => {
  it('持码渲染 children，无码渲染 null（区块门控）', async () => {
    await setupMe(meFixture());
    const { container: granted } = render(
      withProvider(
        <RequirePerm code="menu:teams" scope="tenant">
          <div>受控内容</div>
        </RequirePerm>,
      ),
    );
    expect(granted.textContent).toContain('受控内容');
    const { container: denied } = render(
      withProvider(
        <RequirePerm code="menu:roles" scope="tenant">
          <div>受控内容</div>
        </RequirePerm>,
      ),
    );
    expect(denied.textContent).toBe('');
  });

  it('平台码无隐式旁路：非平台管理员即使持租户/团队码也不可见平台区块', async () => {
    await setupMe(meFixture());
    const { container } = render(
      withProvider(
        <RequirePerm code="tenant:manage" scope="platform">
          <div>平台区块</div>
        </RequirePerm>,
      ),
    );
    expect(container.textContent).toBe('');
  });

  it('码源未下发（phase3 降级）→ fail-open：租户/团队区块照常渲染（后端 403 兜底）', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    for (const scope of ['tenant', 'team'] as const) {
      const { container } = render(
        withProvider(
          <RequirePerm code="menu:anything" scope={scope}>
            <div>降级区块</div>
          </RequirePerm>,
        ),
      );
      expect(container.textContent).toContain('降级区块');
    }
  });
});

describe('ContextSwitcher（批5-3 单一工作区下拉）', () => {
  /** 组件作用域查询（aria-label 落 antd Select 外层 div——testid 内取 selector 避免全局双命中） */
  const switcherSelector = (): HTMLElement =>
    document.querySelector('[data-testid="context-switcher"] .ant-select-selector') as HTMLElement;
  const triggerText = (): string =>
    document.querySelector('[data-testid="context-switcher"] .ant-select')?.textContent ?? '';

  it('渲染单一下拉且默认选中当前工作区（租户 / 团队）', async () => {
    await setupMe(meFixture());
    render(withProvider(<ContextSwitcher />));
    expect(switcherSelector()).not.toBeNull();
    // P2-13 pill 形态 + 极简收口：单租户只显团队名一行（租户副行隐藏）
    expect(triggerText()).toContain('团队一');
    expect(triggerText()).not.toContain('租户一');
  });

  it('跨租户切换：无团队租户可选（切租户），切回跟随团队恢复', async () => {
    const fixture = {
      ...meFixture(),
      tenants: [
        meFixture().tenants[0],
        { id: 't-2', name: '租户二', roleCode: 'tenant_member', roleName: '租户成员', perms: [] },
      ],
    };
    await setupMe(fixture);
    render(withProvider(<ContextSwitcher />));
    fireEvent.mouseDown(switcherSelector());
    const opt = await screen.findByText('租户二（暂无团队）', { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
    fireEvent.click(opt.closest('.ant-select-item-option') ?? opt);
    // 切租户后无团队：Select 回 placeholder + 空态提示
    expect(screen.getByText('暂无团队')).toBeInTheDocument();
    // 切回有团队的租户一：触发器恢复「租户一 / 团队一」（setTenant 跟随 current_team）
    fireEvent.mouseDown(switcherSelector());
    const opt2 = await screen.findByText('团队一', { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
    fireEvent.click(opt2.closest('.ant-select-item-option') ?? opt2);
    // P2-13 pill 形态：主文案=团队名，副文案=租户名（斜杠拼串退役）
    expect(triggerText()).toContain('团队一');
    expect(triggerText()).toContain('租户一');
  });

  it('无租户上下文（phase3 降级 me）时不渲染', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    const { container } = render(withProvider(<ContextSwitcher />));
    expect(container.querySelector('[data-testid="context-switcher"]')).toBeNull();
  });

  it('同租户内切换团队：触发器随选择更新', async () => {
    const fixture = {
      ...meFixture(),
      teams: [
        meFixture().teams[0],
        {
          id: 'tm-2',
          tenantId: 't-1',
          tenantName: '租户一',
          name: '团队二',
          roleCode: 'team_member',
          roleName: '团队成员',
          perms: [],
        },
      ],
    };
    await setupMe(fixture);
    render(withProvider(<ContextSwitcher />));
    fireEvent.mouseDown(switcherSelector());
    const opt = await screen.findByText('团队二', { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
    fireEvent.click(opt.closest('.ant-select-item-option') ?? opt);
    expect(triggerText()).toContain('团队二');
  });
});
