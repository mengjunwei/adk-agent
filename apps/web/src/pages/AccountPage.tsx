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
    <div className="min-h-screen bg-canvas">
      <header className="border-b border-slate-200 bg-surface px-4 py-2">
        <Link to="/" className="text-sm text-brand-700">
          ← 返回列表
        </Link>
      </header>
      <main className="mx-auto max-w-xl space-y-8 p-6">
        <h1 className="text-lg font-semibold">个人设置</h1>
        {desktopMode ? (
          <p className="rounded-md border border-slate-200 bg-surface px-4 py-3 text-sm text-slate-600">
            桌面模式：已连接本机内嵌服务
          </p>
        ) : (
          <section className="space-y-2">
            <h2 className="text-sm font-medium">远程服务器</h2>
            <label className="block text-sm text-slate-600" htmlFor="remote">
              远程服务器地址
            </label>
            <input
              id="remote"
              aria-label="远程服务器地址"
              className="w-full rounded-md border border-slate-300 px-3 py-2"
              placeholder="https://cluster.example.com"
              value={remote}
              onChange={(e) => setRemote(e.target.value)}
            />
            <button className="rounded-md bg-brand-500 px-4 py-2 text-white" onClick={saveRemote}>
              保存地址
            </button>
            {saved ? (
              <p className="text-sm text-green-600">
                {/* 文案独立 span：getByText 精确匹配只拼直接文本子节点，被按钮隔开的裸文本会带上括号 */}
                <span>已保存，立即刷新后生效</span>（
                <button
                  className="underline"
                  type="button"
                  onClick={() => window.location.reload()}
                >
                  立即刷新
                </button>
                ）
              </p>
            ) : null}
          </section>
        )}
        <section>
          <button
            className="rounded-md border border-red-300 px-4 py-2 text-sm text-red-700"
            onClick={() => void logout()}
          >
            退出登录
          </button>
        </section>
      </main>
    </div>
  );
}
