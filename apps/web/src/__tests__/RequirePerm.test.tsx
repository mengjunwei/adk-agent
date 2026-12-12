// RequirePerm 权限守卫 + ContextSwitcher 切换器渲染（A1 Task 5.1）。
import { render, screen, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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

describe('ContextSwitcher', () => {
  it('渲染租户与团队两个下拉且默认选中当前上下文', async () => {
    await setupMe(meFixture());
    render(withProvider(<ContextSwitcher />));
    const tenantSelect = screen.getByLabelText<HTMLSelectElement>('当前租户');
    expect(tenantSelect.value).toBe('t-1');
    const teamSelect = screen.getByLabelText<HTMLSelectElement>('当前团队');
    expect(teamSelect.value).toBe('tm-1');
    expect(screen.getByText('租户一')).toBeInTheDocument();
    expect(screen.getByText('团队一')).toBeInTheDocument();
  });

  it('切换租户后团队跟随（无团队租户 → 团队下拉显示空态）', async () => {
    const fixture = {
      ...meFixture(),
      tenants: [
        meFixture().tenants[0],
        { id: 't-2', name: '租户二', roleCode: 'tenant_member', roleName: '租户成员', perms: [] },
      ],
    };
    await setupMe(fixture);
    render(withProvider(<ContextSwitcher />));
    await userEvent.selectOptions(screen.getByLabelText('当前租户'), 't-2');
    const tenantSelect = screen.getByLabelText<HTMLSelectElement>('当前租户');
    expect(tenantSelect.value).toBe('t-2');
    expect(screen.getByText('暂无团队')).toBeInTheDocument();
    // 切回有团队的租户一：团队下拉恢复并选中跟随结果
    await userEvent.selectOptions(screen.getByLabelText('当前租户'), 't-1');
    expect((screen.getByLabelText('当前团队') as HTMLSelectElement).value).toBe('tm-1');
  });

  it('无租户上下文（phase3 降级 me）时不渲染', async () => {
    await setupMe({ userId: 'u-9', tenantId: 't-9', username: 'legacy', isAdmin: false });
    const { container } = render(withProvider(<ContextSwitcher />));
    expect(container.querySelector('[data-testid="context-switcher"]')).toBeNull();
  });

  it('切换团队下拉写入当前团队', async () => {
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
    await act(async () => {
      await userEvent.selectOptions(screen.getByLabelText('当前团队'), 'tm-2');
    });
    expect((screen.getByLabelText('当前团队') as HTMLSelectElement).value).toBe('tm-2');
  });
});
