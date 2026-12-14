// 组织管理页测试夹具：授权 me 上下文装载 + 路由包装（useParams 页面共用）。
// 批5-1：toast 容器改 antd（App 上下文 + FeedbackBinder 绑桥，@/feedback）。
import { render } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router';
import { App as AntdApp, ConfigProvider } from 'antd';
import { ApiClient, ApiClientProvider } from '@/api/context';
import { FeedbackBinder, resetFeedback } from '@/feedback';

export { resetFeedback };
import { clearMe, fetchMe } from '@/auth/meStore';
import type { Me } from '@/auth/meStore';

export type { Me };
import { tokenStore } from '@/auth/tokenStore';
import type { ReactElement } from 'react';

export function makeMeFixture(perms: {
  isPlatformAdmin?: boolean;
  tenantPerms?: string[];
  teamPerms?: string[];
}): Me {
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: perms.isPlatformAdmin ?? false,
    tenants: [
      {
        id: 't-1',
        name: '租户一',
        roleCode: 'tenant_admin',
        roleName: '租户管理员',
        perms: perms.tenantPerms ?? [],
      },
    ],
    teams: [
      {
        id: 'tm-1',
        tenantId: 't-1',
        tenantName: '租户一',
        name: '团队一',
        roleCode: 'team_admin',
        roleName: '团队管理员',
        perms: perms.teamPerms ?? [],
      },
    ],
  };
}

/** 装载 me 上下文（页面 RequirePerm 门控的数据源）。 */
export async function setupMe(fixture: Me): Promise<void> {
  tokenStore.save('a', 'r');
  const client = { getMe: async () => fixture } as unknown as ApiClient;
  await fetchMe(client);
}

/** 页面渲染：MemoryRouter + 参数路由 + ApiClientProvider（client 可注入页面数据方法 mock）。 */
export function renderPage(
  ui: ReactElement,
  opts: { path: string; route: string; client?: unknown },
): void {
  const client =
    opts.client ?? ({ httpFetch: async () => null } as unknown as ApiClient);
  render(
    <ApiClientProvider client={client as ApiClient}>
      <MemoryRouter initialEntries={[opts.route]}>
        {/* antd App 上下文 + message 桥绑定（页面 msg.success/error 反馈）；
            autoInsertSpaceInButton=false：按钮两汉字自动插空格改变 DOM 文本/无障碍名，关掉 */}
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path={opts.path} element={ui} />
              <Route path="/login" element={<div>登录页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

/** 页面测试统一复位（挂到 beforeEach / afterEach）。 */
export function resetMe(): void {
  localStorage.clear();
  clearMe();
  tokenStore.clear();
}

/** ApiError 形态的 mock 拒绝（组织域错误信封）。 */
export function orgError(code: number, message: string): Error {
  const err = new Error(message) as Error & { envelope: { code: number; message: string }; status: number };
  err.envelope = { code, message };
  err.status = 400;
  err.name = 'ApiError';
  return err;
}
