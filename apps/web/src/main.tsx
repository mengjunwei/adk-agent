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
 * 替代原 ToastHost 挂载（toast 三套归一见 @/feedback）。 */
function ThemedProviders({ children }: { children: ReactNode }) {
  const t = useHtmlTheme();
  return (
    <ConfigProvider locale={zhCN} theme={antdTheme(t)} autoInsertSpaceInButton={false}>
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
