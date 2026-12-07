// 桌面首访配对码（设计 §4.3）：一次性、5 分钟短时效；
// 码展示供本机用户确认，前端随即免密绑定（登录接口免密）自动进入应用。
import { useEffect, useState } from 'react';
import { useApi } from '@/api/context';
import type { PairingCode, TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

const RETRY_DELAY_MS = 3000;

export function PairingGate(props: { onPaired(): void }) {
  const client = useApi();
  const [pairing, setPairing] = useState<PairingCode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const code = await client.httpFetch<PairingCode>('/api/auth/pairing/code', { auth: false });
        if (!alive) return;
        setPairing(code);
        // 自动 claim：免密登录绑定本机用户
        const session = await client.httpFetch<TokenPair>('/api/auth/pairing/login', {
          json: { code: code.code },
          auth: false,
        });
        if (!alive) return;
        tokenStore.save(session.accessToken, session.refreshToken);
        props.onPaired();
      } catch {
        if (alive) {
          // 失败即清码：重试期间回到占位形态（setState 在异步回调内，不触发级联渲染规则）
          setPairing(null);
          setError('配对失败，正在重试…');
        }
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, attempt, props]);

  // 失败/过期自动重试：3s 后重新获取新码走完整流程。
  useEffect(() => {
    if (error === null) return;
    const timer = setTimeout(() => {
      setError(null);
      setAttempt((n) => n + 1);
    }, RETRY_DELAY_MS);
    return () => clearTimeout(timer);
  }, [error]);

  return (
    <div className="login-page">
      <div className="bg-layer" aria-hidden="true" />
      <div className="login-card">
        {/* 品牌区：四方格母题 + 标题 */}
        <div className="brand">
          <div className="logo-icon">
            <svg width="40" height="40" viewBox="0 0 28 28" fill="none" aria-hidden="true">
              <rect x="2" y="2" width="10" height="10" rx="2.5" fill="#7dd3fc" />
              <rect x="16" y="2" width="10" height="10" rx="2.5" fill="#38bdf8" opacity="0.72" />
              <rect x="2" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.5" />
              <rect x="16" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.28" />
            </svg>
          </div>
          <h1>首次使用配对</h1>
        </div>
        {error ? (
          <p className="form-error mb-3 text-center" role="alert">
            {error}
          </p>
        ) : (
          <>
            <p className="mb-4 text-center text-[13px] text-[var(--muted)]">
              本机配对码（5 分钟内有效）
            </p>
            <p className="mb-2 text-center font-mono text-5xl tracking-[0.4em] tabular-nums text-[var(--text-h)]">
              {pairing?.code ?? '······'}
            </p>
            <p className="text-center text-xs text-[var(--muted)]">
              正在自动完成本机绑定…
            </p>
          </>
        )}
        <div className="login-footer">
          <span className="foot-label">设备配对</span>
        </div>
      </div>
    </div>
  );
}
