import { useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import { REMOTE_BASE_KEY } from '@/api/baseUrl';
import { tokenStore } from '@/auth/tokenStore';
import { desktopMode } from '@/env';

export function AccountPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [remote, setRemote] = useState(() => {
    try {
      return localStorage.getItem(REMOTE_BASE_KEY) ?? '';
    } catch {
      return '';
    }
  });
  const [saved, setSaved] = useState(false);

  const logout = async () => {
    try {
      await client.httpFetch('/api/auth/logout', { json: {} });
    } catch {
      // 登出请求失败也继续清除本地态（服务端 token 由过期自然回收）
    }
    tokenStore.clear();
    navigate('/login');
  };

  const saveRemote = () => {
    try {
      localStorage.setItem(REMOTE_BASE_KEY, remote.trim());
      setSaved(true);
    } catch {
      // localStorage 不可用：忽略（同源模式不需要远程地址）
    }
  };

  return (
    <div className="flex min-h-screen flex-col">
      {/* 页面顶栏（main-header 语言） */}
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>个人设置</h2>
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 返回列表
          </Link>
        </div>
      </header>

      {/* 内容区：窄栏表单卡（card 底 + 发丝边 + 车削阴影） */}
      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-xl">
          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] p-6 [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            {desktopMode ? (
              <p className="rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-4 py-3 text-sm text-[var(--muted-light)]">
                桌面模式：已连接本机内嵌服务
              </p>
            ) : (
              <section className="space-y-2">
                <h2 className="text-sm font-semibold text-[var(--text-h)]">远程服务器</h2>
                <label className="field-label" htmlFor="remote">
                  远程服务器地址
                </label>
                <input
                  id="remote"
                  aria-label="远程服务器地址"
                  className="form-control"
                  placeholder="https://cluster.example.com"
                  value={remote}
                  onChange={(e) => setRemote(e.target.value)}
                />
                <div className="flex items-center gap-3 pt-2">
                  <button type="button" className="btn-primary" onClick={saveRemote}>
                    保存地址
                  </button>
                  {saved ? (
                    <p className="text-sm text-[var(--done)]">
                      {/* 文案独立 span：getByText 精确匹配只拼直接文本子节点，被按钮隔开的裸文本会带上括号 */}
                      <span>已保存，立即刷新后生效</span>（
                      <button
                        className="cursor-pointer underline"
                        type="button"
                        onClick={() => window.location.reload()}
                      >
                        立即刷新
                      </button>
                      ）
                    </p>
                  ) : null}
                </div>
              </section>
            )}

            <section className="mt-8 border-t border-[var(--border)] pt-5">
              {/* 危险操作：红系描边淡底（danger plain 语言） */}
              <button
                type="button"
                className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] px-4 py-2 text-sm font-medium text-[var(--error)] transition-all hover:border-[var(--error)] hover:bg-[rgba(248,113,113,0.14)]"
                onClick={() => void logout()}
              >
                退出登录
              </button>
            </section>
          </div>
        </div>
      </main>
    </div>
  );
}
