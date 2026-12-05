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
    <div className="flex min-h-screen flex-col items-center justify-center gap-6 bg-canvas">
      <h1 className="text-lg font-semibold">首次使用配对</h1>
      {error ? (
        <p className="text-sm text-red-600">{error}</p>
      ) : (
        <>
          <p className="text-sm text-slate-600">本机配对码（5 分钟内有效）</p>
          <p className="font-mono text-5xl tracking-[0.4em] tabular-nums">
            {pairing?.code ?? '······'}
          </p>
          <p className="text-xs text-slate-400">正在自动完成本机绑定…</p>
        </>
      )}
    </div>
  );
}
