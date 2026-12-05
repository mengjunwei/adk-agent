import { useState } from 'react';
import { useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';
import { ApiError } from '@/api/client';
import { desktopMode } from '@/env';
import { PairingGate } from '@/pages/PairingGate';

export function LoginPage() {
  const client = useApi();
  const navigate = useNavigate();
  // hooks 全部置于桌面分支之前：提前 return 不得截断 hooks 调用序列（rules-of-hooks）。
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // 桌面首访：先走 6 位配对码免密绑定本机用户；浏览器模式与配对完成后回落账号表单。
  if (desktopMode && tokenStore.accessToken === null) {
    return <PairingGate onPaired={() => navigate('/')} />;
  }

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const data = await client.httpFetch<TokenPair>('/api/auth/login', {
        json: { username, password },
        auth: false,
      });
      tokenStore.save(data.accessToken, data.refreshToken);
      navigate('/');
    } catch (e: unknown) {
      setError(e instanceof ApiError ? e.envelope.message : '登录失败，请稍后重试');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex min-h-screen items-center justify-center bg-canvas">
      <form
        className="w-96 rounded-xl border border-slate-200 bg-surface p-8 shadow-sm"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <h1 className="mb-6 text-xl font-semibold">登录 adk-agent</h1>
        <label className="mb-1 block text-sm text-slate-600" htmlFor="username">
          用户名
        </label>
        <input
          id="username"
          className="mb-4 w-full rounded-md border border-slate-300 px-3 py-2"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          autoComplete="username"
        />
        <label className="mb-1 block text-sm text-slate-600" htmlFor="password">
          密码
        </label>
        <input
          id="password"
          type="password"
          className="mb-6 w-full rounded-md border border-slate-300 px-3 py-2"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
        {error ? <p className="mb-4 text-sm text-red-600">{error}</p> : null}
        <button
          type="submit"
          disabled={busy || username.length === 0 || password.length === 0}
          className="w-full rounded-md bg-brand-500 py-2 text-white disabled:opacity-50"
        >
          登录
        </button>
      </form>
    </div>
  );
}
