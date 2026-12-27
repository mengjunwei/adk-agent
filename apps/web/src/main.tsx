// 全工程唯一允许 import @tauri-apps/api 的位置（Global Constraints）。
// antd v5 + React 19 官方兼容补丁：必须早于任何 antd 渲染（wave/静态方法）。
import '@ant-design/v5-patch-for-react-19';
import { isTauri } from '@tauri-apps/api/core';
import { StrictMode, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { HashRouter } from 'react-router';
import { App as AntdApp, ConfigProvider } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import { ApiClient } from '@/api/client';
import { resolveBaseURL } from '@/api/baseUrl';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { MeProvider } from '@/auth/MeContext';
import { antdTheme, useHtmlTheme } from '@/antdTheme';
import { FeedbackBinder } from '@/feedback';
import { setDesktopMode } from '@/env';
import { initTheme } from '@/theme';
import { AppRouter } from '@/router';
import '@/index.css';

setDesktopMode(isTauri());
// 全局主题早于挂载：SPA 任意直达页（列表/设置/登录）data-theme 即时就位
initTheme();

// 启动装配：baseURL 运行时发现 → ApiClient → 能力探测 → 路由。
// unconfigured 时渲染配置引导（远程地址输入），配置后 reload 重试。
void boot();

async function boot(): Promise<void> {
  const resolution = await resolveBaseURL();
  const rootEl = document.getElementById('root');
  if (!rootEl) return;
  if (resolution.kind === 'unconfigured') {
    createRoot(rootEl).render(<UnconfiguredGate />);
    return;
  }
  const client = new ApiClient({ baseURL: resolution.baseURL });
  createRoot(rootEl).render(
    <StrictMode>
      {/* HashRouter：后端静态托管 fallback 落 404 信封（非 index.html），
          BrowserRouter 深链接刷新会 404——路由刷新依赖 hash 兜底（static_files.rs §注释）。 */}
      <HashRouter>
        <ApiClientProvider client={client}>
          <MeProvider>
            <CapabilitiesProvider client={client}>
              <ThemedProviders>
                <AppRouter />
              </ThemedProviders>
            </CapabilitiesProvider>
          </MeProvider>
        </ApiClientProvider>
      </HashRouter>
    </StrictMode>,
  );
}

/** antd 上下文根：locale + 主题（跟 data-theme 切换算法）+ App（message 桥宿主）。
 * 替代原 ToastHost 挂载（toast 三套归一见 @/feedback）。
 * getPopupContainer：弹层就地渲染到触发元素父节点（item 166）——Windows 高 DPR
 * （150% 缩放）+ 多显示器环境下 rc-trigger 的 body 级全局定位在停车位
 * （-1000vw/-1000vh）与触发器坐标混合计算，内联 left/top 飞出视口（实测
 * left:19609px / rect -18900,-12900），全部下拉不可用；父容器局部坐标绕开该
 * 路径。副作用面：Modal 的 getContainer 缺省取本配置（antd es/modal/Modal.js
 * L157），而 @rc-component/portal 以无参形式调用该函数——node 须按 undefined
 * 防御回退 body（否则打开任一 Modal 即 TypeError 崩树）；message 走 App 宿主
 * 不受影响；本应用无 Tooltip/Popconfirm/Dropdown。 */
function ThemedProviders({ children }: { children: ReactNode }) {
  const t = useHtmlTheme();
  return (
    <ConfigProvider
      locale={zhCN}
      theme={antdTheme(t)}
      autoInsertSpaceInButton={false}
      getPopupContainer={(node) => node?.parentElement ?? document.body}
    >
      <AntdApp>
        <FeedbackBinder />
        {children}
      </AntdApp>
    </ConfigProvider>
  );
}

function UnconfiguredGate() {
  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-4 bg-canvas">
      <h1 className="text-lg font-semibold">未检测到可用的服务端</h1>
      <p className="text-sm text-slate-600">
        请配置远程服务器地址（登录页右上角入口，或个人设置页）
      </p>
      <a className="rounded-md bg-brand-500 px-4 py-2 text-white" href="/login">
        前往配置
      </a>
    </div>
  );
}
