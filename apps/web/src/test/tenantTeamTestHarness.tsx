// 组织管理页测试夹具：授权 me 上下文装载 + 路由包装（useParams 页面共用）。
// 批5-1：toast 容器改 antd（App 上下文 + FeedbackBinder 绑桥，@/feedback）。
// 批5-2：共享 pickSelectOption（antd Select 点选，等价原生 selectOptions 语义）。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { App as AntdApp, ConfigProvider } from 'antd';
import { ApiClient, ApiClientProvider } from '@/api/context';
import { FeedbackBinder, resetFeedback } from '@/feedback';

export { resetFeedback };

/** 祖先链取第一个显式声明的 pointer-events（与 user-event 的 cssPointerEvents 判定同口径：
 * 自身向上找第一个非 inherit/unset 的计算值）。antd Table 加载遮罩把 pointer-events:none 声明
 * 在 `.ant-spin-container`（.ant-spin-blur）上，行内按钮是继承该值。 */
function declaredPointerEvents(el: Element): string {
  for (let node: Element | null = el; node; node = node.parentElement) {
    const v = window.getComputedStyle(node).pointerEvents;
    if (v && v !== 'inherit' && v !== 'unset') return v;
  }
  return 'auto';
}

/** 点击前置门槛：① 遮罩期 pointer-events:none（user-event 直接抛 `Unable to perform pointer
 * interaction…pointer-events: none`）；② disabled / aria-disabled 未撤（点击不生效，后续断言
 * 空等）；③ antd Button 的 loading 态（`handleClick` 对 innerLoading 直接吞点击，且 innerLoading
 * 与 Spin 同款只在 effect 里复位，比 props 晚一帧）。 */
function clickHurdles(el: HTMLElement): string[] {
  const hurdles: string[] = [];
  if (declaredPointerEvents(el) === 'none') {
    hurdles.push('pointer-events:none（antd 加载遮罩 ant-spin-blur 期）');
  }
  const disabled =
    (el as Partial<HTMLButtonElement>).disabled === true ||
    el.hasAttribute('disabled') ||
    el.getAttribute('aria-disabled') === 'true' ||
    el.closest('[aria-disabled="true"], [disabled]') != null;
  if (disabled) hurdles.push('disabled/aria-disabled 未撤');
  if (el.closest('.ant-btn-loading') != null)
    hurdles.push('antd Button loading 未撤（点击会被吞）');
  return hurdles;
}

/** 等目标真正可点（pointer-events 非 none 且 enabled / 非 loading）再返回元素。
 * 确定性等待：条件转真即过（waitFor 轮询），不加固定 sleep、不放宽断言语义。 */
export async function waitForClickable(target: () => HTMLElement): Promise<HTMLElement> {
  return waitFor(() => {
    const node = target();
    const hurdles = clickHurdles(node);
    if (hurdles.length > 0) {
      throw new Error(`点击目标尚不可点：${hurdles.join('；')}`);
    }
    return node;
  });
}

/** 遮罩/禁用态收口的「可点再点」：等目标可点后再交给 userEvent.click。
 * 根因：antd Spin 的 spinning 反相只落 effect——props 变 false 后仍有一帧 `.ant-spin-blur` 盖住
 * 表格，而 `waitFor(getBy…)` 在该帧就会放行，随后 user-event 偶发抛 pointer-events:none（或
 * 赶上 innerLoading 未撤被吞点击）。故点前先按目标祖先链等可点。
 * 仅用于「点击应当生效」的用例；专测置灰不生效的用例请保留裸 userEvent.click。 */
export async function clickWhenReady(target: () => HTMLElement): Promise<void> {
  await userEvent.click(await waitForClickable(target));
}

/** antd Select 点选（jsdom）：mouseDown 开下拉 → 点选项文本（label=可见文案）。
 * 点击用 fireEvent（下拉 motion prepare 期 pointer-events:none 会拒 userEvent 指针）。 */
export async function pickSelectOption(label: string | RegExp, optionText: string): Promise<void> {
  fireEvent.mouseDown(screen.getByLabelText(label).closest('.ant-select-selector')!);
  const option = await screen.findByText(optionText, { selector: '.ant-select-item-option-content' }, { timeout: 3000 });
  fireEvent.click(option.closest('.ant-select-item-option') ?? option);
}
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

/** 档② 多团队 fixture（单租户+多团队——归属列三档断言共用，E 件归属列波） */
export function makeMultiTeamMe(perms?: { tenantPerms?: string[]; teamPerms?: string[] }): Me {
  const tenantPerms = perms?.tenantPerms ?? [];
  const teamPerms = perms?.teamPerms ?? [];
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [{ id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [...tenantPerms] }],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: [...teamPerms] },
      { id: 'tm-2', tenantId: 't-1', tenantName: '租户一', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: [...teamPerms] },
    ],
  };
}

/** 档① 多租户+多团队 fixture（归属列三档断言共用——E 件归属列波） */
export function makeMultiTenantMe(perms?: { tenantPerms?: string[]; teamPerms?: string[] }): Me {
  const tenantPerms = perms?.tenantPerms ?? [];
  const teamPerms = perms?.teamPerms ?? [];
  return {
    user: { id: 'u-1', username: 'admin', displayName: '管理员' },
    isPlatformAdmin: false,
    tenants: [
      { id: 't-1', name: '租户一', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [...tenantPerms] },
      { id: 't-2', name: '租户二', roleCode: 'tenant_admin', roleName: '租户管理员', perms: [...tenantPerms] },
    ],
    teams: [
      { id: 'tm-1', tenantId: 't-1', tenantName: '租户一', name: '团队一', roleCode: 'team_admin', roleName: '团队管理员', perms: [...teamPerms] },
      { id: 'tm-2', tenantId: 't-2', tenantName: '租户二', name: '团队二', roleCode: 'team_admin', roleName: '团队管理员', perms: [...teamPerms] },
    ],
  };
}

/** ApiError 形态的 mock 拒绝（组织域错误信封）。 */
export function orgError(code: number, message: string): Error {
  const err = new Error(message) as Error & { envelope: { code: number; message: string }; status: number };
  err.envelope = { code, message };
  err.status = 400;
  err.name = 'ApiError';
  return err;
}
