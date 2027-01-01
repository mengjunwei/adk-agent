import { useState } from 'react';
import { useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';
import { fetchMe } from '@/auth/meStore';
import { ApiError } from '@/api/client';
import { desktopMode } from '@/env';
import { PairingGate } from '@/pages/PairingGate';

/** 品牌四方格母题（对齐参考实现：40px 四方块，冰蓝四档透明度）。 */
function BrandMark() {
  return (
    <svg width="40" height="40" viewBox="0 0 28 28" fill="none" aria-hidden="true">
      <rect x="2" y="2" width="10" height="10" rx="2.5" fill="#7dd3fc" />
      <rect x="16" y="2" width="10" height="10" rx="2.5" fill="#38bdf8" opacity="0.72" />
      <rect x="2" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.5" />
      <rect x="16" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.28" />
    </svg>
  );
}

export function LoginPage() {
  const client = useApi();
  const navigate = useNavigate();
  // hooks 全部置于桌面分支之前：提前 return 不得截断 hooks 调用序列（rules-of-hooks）。
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // 桌面首访：先走 6 位配对码免密绑定本机用户；浏览器模式与配对完成后回落账号表单。
  if (desktopMode && tokenStore.accessToken === null) {
    return (
      <PairingGate
        onPaired={() => {
          // 配对成功同样装载 me 再进壳
          void fetchMe(client).then(() => navigate('/'));
        }}
      />
    );
  }

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const data = await client.httpFetch<TokenPair>('/api/auth/login', {
        json: { username, password },
        auth: false,
      });
      // 切换账号：以新会话替换已有会话前先清空上一会话的凭据——tokenStore.clear()
      // 会通知派生缓存（如 useAttachmentBlob 的 blob 缓存）整体 revoke，上一用户的
      // 附件 URL 不会留给下一用户（item 318）。
      if (tokenStore.accessToken !== null || tokenStore.refreshToken !== null) {
        tokenStore.clear();
      }
      tokenStore.save(data.accessToken, data.refreshToken);
      // 登录成功装载 me（菜单/路由权限判定数据源；MeProvider 挂载期 token 缺席由此处触发）
      await fetchMe(client);
      navigate('/');
    } catch (e: unknown) {
      setError(e instanceof ApiError ? e.envelope.message : '登录失败，请稍后重试');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-page">
      {/* 背景：仪器点阵坐标纸 + 顶部冷光（bg-layer::before/::after 承载） */}
      <div className="bg-layer" aria-hidden="true" />

      {/* 登录卡片（玻璃卡 + 弹入动画） */}
      <div className="login-card">
        {/* 品牌区：logo 框 + 渐变字标题 + 副标题 */}
        <div className="brand">
          <div className="logo-icon">
            <BrandMark />
          </div>
          <h1>adk-agent</h1>
          <p className="subtitle">自托管 AI Agent 工作台</p>
        </div>

        {/* 本地账号表单 */}
        <form
          className="local-form"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <div className="form-field">
            <input
              id="username"
              className="form-input"
              type="text"
              placeholder="用户名"
              autoComplete="username"
              aria-label="用户名"
              disabled={busy}
              value={username}
              onChange={(e) => setUsername(e.target.value)}
            />
          </div>
          <div className="form-field">
            <input
              id="password"
              className="form-input"
              type={showPassword ? 'text' : 'password'}
              placeholder="密码"
              autoComplete="current-password"
              aria-label="密码"
              disabled={busy}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
            <button
              type="button"
              className="pwd-toggle"
              aria-label={showPassword ? '隐藏密码' : '显示密码'}
              onClick={() => setShowPassword((v) => !v)}
            >
              {/* 眼睛/闭眼线性图标（手写 SVG，16px stroke） */}
              {showPassword ? (
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                  <path d="M9.88 9.88a3 3 0 1 0 4.24 4.24" />
                  <path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68" />
                  <path d="M6.61 6.61A13.526 13.526 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61" />
                  <line x1="2" x2="22" y1="2" y2="22" />
                </svg>
              ) : (
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                  <path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z" />
                  <circle cx="12" cy="12" r="3" />
                </svg>
              )}
            </button>
          </div>

          {error ? <p className="form-error">{error}</p> : null}

          <button type="submit" className="submit-btn" disabled={busy || !username || !password}>
            {busy ? (
              <span className="btn-loading">
                <span className="spinner small" /> 处理中…
              </span>
            ) : (
              '登录'
            )}
          </button>
        </form>

        {/* 页脚：mono 微标签 */}
        <div className="login-footer">
          <span className="foot-label">安全访问</span>
        </div>
      </div>
    </div>
  );
}
