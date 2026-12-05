import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { ModelDto, Page, SessionDto, SessionSettings } from '@/api/types';

const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
const APPROVAL_POLICIES = ['always', 'if_needed', 'auto'] as const;

// wire SessionSettings 全字段为 string | null（None=null 回落全局默认）；
// 会话 settings 字段为 null（从未配置过）时以此空值形态作为编辑底稿。
const EMPTY_SETTINGS: SessionSettings = {
  modelId: null,
  thinkingLevel: null,
  approvalPolicy: null,
  sandboxMode: null,
};

export function SessionSettingsPage() {
  const { id } = useParams();
  const sessionId = id ?? '';
  const client = useApi();
  const [settings, setSettings] = useState<SessionSettings | null>(null);
  const [models, setModels] = useState<ModelDto[]>([]);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const detail = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        const page = await client.httpFetch<Page<ModelDto>>('/api/models');
        if (!alive) return;
        setSettings(detail.settings ?? EMPTY_SETTINGS);
        setModels(page.items);
      } catch {
        if (alive) setError('设置加载失败，请刷新重试');
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId]);

  const save = async () => {
    setSaved(false);
    setError(null);
    try {
      await client.httpFetch(`/api/sessions/${sessionId}`, { method: 'PATCH', json: { settings } });
      setSaved(true);
    } catch {
      setError('保存失败，请稍后重试');
    }
  };

  if (settings === null && error === null)
    return <div className="p-6 text-sm text-slate-500">加载中…</div>;

  return (
    <div className="min-h-screen bg-canvas">
      <header className="border-b border-slate-200 bg-surface px-4 py-2">
        <Link to={`/sessions/${sessionId}`} className="text-sm text-brand-700">
          ← 返回会话
        </Link>
      </header>
      <main className="mx-auto max-w-xl space-y-6 p-6">
        <h1 className="text-lg font-semibold">会话设置</h1>
        {error ? <p className="text-sm text-red-600">{error}</p> : null}
        <label className="block text-sm" htmlFor="model">
          模型
        </label>
        <select
          id="model"
          aria-label="模型"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.modelId ?? ''}
          onChange={(e) =>
            setSettings((s) => ({
              ...(s ?? EMPTY_SETTINGS),
              modelId: e.target.value.length > 0 ? e.target.value : null,
            }))
          }
        >
          <option value="">跟随默认</option>
          {models.map((m) => (
            <option key={m.id} value={m.id}>
              {m.displayName}
            </option>
          ))}
        </select>
        <label className="block text-sm" htmlFor="thinking">
          思考级别
        </label>
        <select
          id="thinking"
          aria-label="思考级别"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.thinkingLevel ?? 'off'}
          onChange={(e) =>
            setSettings((s) => ({
              ...(s ?? EMPTY_SETTINGS),
              thinkingLevel: e.target.value as SessionSettings['thinkingLevel'],
            }))
          }
        >
          {THINKING_LEVELS.map((lv) => (
            <option key={lv} value={lv}>
              {lv}
            </option>
          ))}
        </select>
        <label className="block text-sm" htmlFor="approval">
          审批策略
        </label>
        <select
          id="approval"
          aria-label="审批策略"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.approvalPolicy ?? 'if_needed'}
          onChange={(e) =>
            setSettings((s) => ({
              ...(s ?? EMPTY_SETTINGS),
              approvalPolicy: e.target.value as SessionSettings['approvalPolicy'],
            }))
          }
        >
          {APPROVAL_POLICIES.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
        <button
          className="rounded-md bg-brand-500 px-4 py-2 text-white"
          onClick={() => void save()}
        >
          保存设置
        </button>
        {saved ? <p className="text-sm text-green-600">已保存</p> : null}
      </main>
    </div>
  );
}
