import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { ModelDto, Page, SessionDto, SessionSettings } from '@/api/types';

const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
const APPROVAL_POLICIES = ['always', 'if_needed', 'auto'] as const;
const THINKING_LABELS: Record<string, string> = { off: '关闭', low: '低', medium: '中', high: '高' };
const APPROVAL_LABELS: Record<string, string> = { always: '总是确认', if_needed: '按需确认', auto: '自动批准' };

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
        // 模型清单走团队路径（Task 4.4 契约切换，门控降为 provider:read）：会话归属
        // 团队反查（detail.teamId）；无团队归属时留空（下拉占位），不盲发请求
        if (detail.teamId) {
          // /api/teams/{teamId}/models 返回裸数组（非 Page 信封）：双形态兼容——数组直取，信封取 items
          const page = await client.httpFetch<Page<ModelDto> | ModelDto[]>(`/api/teams/${detail.teamId}/models`);
          if (!alive) return;
          setModels(Array.isArray(page) ? page : (page.items ?? []));
        }
        if (!alive) return;
        setSettings(detail.settings ?? EMPTY_SETTINGS);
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
    return <div className="h-full bg-[var(--bg)] px-6 py-5 text-sm text-[var(--muted)]">加载中…</div>;

  return (
    <div className="flex h-full flex-col">
      {/* 页面顶栏（main-header 语言） */}
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>会话设置</h2>
        </div>
        <div className="header-right">
          <Link to={`/sessions/${sessionId}`} className="header-link">
            ← 返回会话
          </Link>
        </div>
      </header>

      {/* 内容区：窄栏设置卡 */}
      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-xl space-y-5">
          {error ? (
            <div className="rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
              {error}
            </div>
          ) : null}
          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] p-6 [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <label className="field-label" htmlFor="model">
              模型
            </label>
            <select
              id="model"
              aria-label="模型"
              className="form-control"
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
            <label className="field-label mt-4" htmlFor="thinking">
              思考级别
            </label>
            <select
              id="thinking"
              aria-label="思考级别"
              className="form-control"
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
                  {THINKING_LABELS[lv] ?? lv}
                </option>
              ))}
            </select>
            <label className="field-label mt-4" htmlFor="approval">
              审批策略
            </label>
            <select
              id="approval"
              aria-label="审批策略"
              className="form-control"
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
                  {APPROVAL_LABELS[p] ?? p}
                </option>
              ))}
            </select>
            <div className="flex items-center gap-3 pt-5">
              <button type="button" className="btn-primary" onClick={() => void save()}>
                保存设置
              </button>
              {saved ? <p className="text-sm text-[var(--done)]">已保存</p> : null}
            </div>
          </div>
        </div>
      </main>
    </div>
  );
}
