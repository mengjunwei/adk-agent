import { useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import { REMOTE_BASE_KEY } from '@/api/baseUrl';
import { clearMe } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';
import { desktopMode } from '@/env';
import { useShowReasoning } from '@/prefs';

export function AccountPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [showReasoning, setShowReasoning] = useShowReasoning();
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
      // B2 修复：经 client.logout() 携带本地 refreshToken 吊销服务端会话。
      // 吊销失败（网络异常等）不阻塞退出——清空本地凭据是退出的主要安全目的，
      // 服务端残留 token 由 TTL 过期自然回收（无提示文案，静默降级）
      await client.logout();
    } catch {
      // 失败路径同样清本地：凭据不保留，回登录页
    }
    tokenStore.clear();
    clearMe();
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
    <div className="flex h-full flex-col">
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
              {/* 消息流偏好（参照 settings.messageStreamShowReasoning 行：标题 + 说明 +
                  开关）：拨动即生效并持久化——打开中的会话页即时重算 */}
              <h2 className="text-sm font-semibold text-[var(--text-h)]">消息流</h2>
              <div className="mt-3 flex items-start justify-between gap-6">
                <div className="min-w-0">
                  <label className="text-sm text-[var(--text)]" htmlFor="show-reasoning">
                    显示思考过程
                  </label>
                  <p className="mt-1 text-sm leading-normal text-[var(--muted)]">
                    在消息流中展示完整的模型思考内容；关闭时每轮仍展示第一次思考。
                  </p>
                </div>
                <button
                  type="button"
                  role="switch"
                  id="show-reasoning"
                  aria-label="显示思考过程"
                  aria-checked={showReasoning}
                  data-testid="show-reasoning-switch"
                  onClick={() => setShowReasoning(!showReasoning)}
                  className={`relative mt-0.5 inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
                    showReasoning
                      ? 'border-[var(--accent)] bg-[var(--accent)]'
                      : 'border-[var(--border)] bg-[var(--tool-inset-bg)]'
                  }`}
                >
                  <span
                    aria-hidden="true"
                    className={`inline-block size-3.5 rounded-full bg-white shadow-sm transition-transform ${
                      showReasoning ? 'translate-x-[18px]' : 'translate-x-[2px]'
                    }`}
                  />
                </button>
              </div>
            </section>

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
