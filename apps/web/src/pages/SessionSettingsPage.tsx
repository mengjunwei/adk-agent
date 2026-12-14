// 会话设置（批4b · 供应商中心模型选择 v8）：供应商绑定（必填）→ 模型级联
// （optgroup 按供应商分组、组首默认锚）→ 任务类型（能力自动路由信号，受控五值）。
// 能力徽标拼入模型 option 文本；用途筛选 chips 过滤非选中组模型行。
// 能力路由语义（批4a 终裁）：taskType ≠ general 时按 tags 同名词路由，无匹配 → 后端
// 1001 显式报错（前端保存不拦——路由判定在运行侧，设置页只采集信号）。
import { useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { ModelDto, Page, ProviderDto, SessionDto, SessionSettings } from '@/api/types';

const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
const APPROVAL_POLICIES = ['always', 'if_needed', 'auto'] as const;
const THINKING_LABELS: Record<string, string> = { off: '关闭', low: '低', medium: '中', high: '高' };
const APPROVAL_LABELS: Record<string, string> = { always: '总是确认', if_needed: '按需确认', auto: '自动批准' };

// 任务类型（批4a 受控五值；general = 不路由走供应商默认锚）
const TASK_TYPES = ['general', 'complex', 'vision', 'compaction', 'simple'] as const;
const TASK_TYPE_LABELS: Record<string, string> = {
  general: '通用（走默认模型）',
  complex: '复杂任务',
  vision: '视觉任务',
  compaction: '压缩摘要',
  simple: '简单任务',
};

const TAG_LABELS: Record<string, string> = {
  complex: '复杂',
  vision: '视觉',
  compaction: '压缩',
  simple: '简单',
};

// wire SessionSettings 全字段（v8：providerId 必填、taskType 路由信号新增）；
// 会话 settings 字段为 null（从未配置过）时以此空值形态作为编辑底稿。
const EMPTY_SETTINGS: SessionSettings = {
  modelId: null,
  providerId: '',
  taskType: null,
  thinkingLevel: null,
  approvalPolicy: null,
  sandboxMode: null,
};

const TAG_FILTERS = ['complex', 'vision', 'compaction', 'simple'] as const;

export function SessionSettingsPage() {
  const { id } = useParams();
  const sessionId = id ?? '';
  const client = useApi();
  const [settings, setSettings] = useState<SessionSettings | null>(null);
  const [providers, setProviders] = useState<ProviderDto[]>([]);
  const [models, setModels] = useState<ModelDto[]>([]);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 用途筛选 chips（批4b）：选中的 tag 过滤模型下拉行（对选中模型本身不生效）
  const [tagFilter, setTagFilter] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const detail = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        // 供应商 + 模型清单走团队路径（provider:read 门控）：会话归属团队反查
        if (detail.teamId) {
          const [providerRows, modelPage] = await Promise.all([
            client.listProviders(detail.teamId),
            client.httpFetch<Page<ModelDto> | ModelDto[]>(`/api/teams/${detail.teamId}/models`),
          ]);
          if (!alive) return;
          setProviders(providerRows);
          setModels(Array.isArray(modelPage) ? modelPage : (modelPage.items ?? []));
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

  /** 模型 option 文本：displayName + 能力徽标（tags 受控词表中文拼接）。 */
  const modelLabel = (m: ModelDto): string => {
    const badges = m.capabilities.tags.map((t) => TAG_LABELS[t] ?? t).join('/');
    return badges ? `${m.displayName}（${badges}）` : m.displayName;
  };

  // 级联：模型下拉按「会话绑定供应商」过滤（一致性守卫前置——modelId 必属 providerId，
  // 跨供应商组合由前端拦下，后端守卫兜底）；optgroup 组名 = 供应商、组首 = 默认锚模型。
  const scopedModels = useMemo(
    () => models.filter((m) => m.providerId === (settings?.providerId ?? '') || !settings?.providerId),
    [models, settings?.providerId],
  );
  const filteredModels = useMemo(
    () =>
      tagFilter
        ? scopedModels.filter((m) => m.capabilities.tags.includes(tagFilter) || m.id === settings?.modelId)
        : scopedModels,
    [scopedModels, tagFilter, settings?.modelId],
  );
  /** optgroup 分组：默认锚模型置组首，其余按 displayName；组 = 有模型的供应商。 */
  const grouped = useMemo(() => {
    const byProvider = new Map<string, ModelDto[]>();
    for (const m of filteredModels) {
      const list = byProvider.get(m.providerId) ?? [];
      list.push(m);
      byProvider.set(m.providerId, list);
    }
    return [...byProvider.entries()].map(([pid, list]) => {
      const provider = providers.find((p) => p.id === pid);
      const sorted = [...list].sort((a, b) => {
        if (a.isDefault !== b.isDefault) return a.isDefault ? -1 : 1;
        return a.modelKey.localeCompare(b.modelKey);
      });
      return { provider, models: sorted };
    });
  }, [filteredModels, providers]);

  const save = async () => {
    setSaved(false);
    setError(null);
    try {
      // providerId 必填（v8 破坏性契约；后端 404 防探测异团队/不存在）
      if (!settings?.providerId) {
        setError('请先选择供应商（必选）');
        return;
      }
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
            {/* 供应商绑定（v8 必填第一层；解析链一级锚） */}
            <label className="field-label" htmlFor="provider">
              供应商（必选）
            </label>
            <select
              id="provider"
              aria-label="供应商"
              className="form-control"
              value={settings?.providerId ?? ''}
              onChange={(e) =>
                setSettings((s) => ({
                  ...(s ?? EMPTY_SETTINGS),
                  providerId: e.target.value,
                  // 切供应商时模型一致性守卫前置：旧 modelId 属旧供应商 → 斩断回落默认锚
                  modelId: models.find((m) => m.id === s?.modelId)?.providerId === e.target.value ? s?.modelId ?? null : null,
                }))
              }
            >
              <option value="" disabled>
                选择供应商…
              </option>
              {providers.map((p) => (
                <option key={p.id} value={p.id} disabled={!p.enabled}>
                  {p.name}
                  {p.enabled ? '' : '（已停用）'}
                </option>
              ))}
            </select>

            {/* 模型级联（optgroup 按供应商分组、组首默认锚；能力徽标拼入 option 文本） */}
            <label className="field-label mt-4" htmlFor="model">
              模型（组首为供应商默认锚）
            </label>
            <div className="mb-1.5 flex flex-wrap items-center gap-1.5">
              {TAG_FILTERS.map((t) => (
                <button
                  key={t}
                  type="button"
                  className={`cursor-pointer rounded-full border px-2.5 py-0.5 text-xs transition-colors ${
                    tagFilter === t
                      ? 'border-[rgba(56,189,248,0.3)] bg-[var(--accent-dim)] text-[var(--accent)]'
                      : 'border-[var(--border)] text-[var(--muted)] hover:bg-[rgba(56,189,248,0.07)]'
                  }`}
                  onClick={() => setTagFilter((cur) => (cur === t ? null : t))}
                >
                  {TAG_LABELS[t] ?? t}
                </button>
              ))}
              {tagFilter ? (
                <button type="button" className="cursor-pointer text-xs text-[var(--muted)] underline-offset-2 hover:underline" onClick={() => setTagFilter(null)}>
                  清除筛选
                </button>
              ) : null}
            </div>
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
              <option value="">跟随默认（供应商默认锚）</option>
              {grouped.map(({ provider, models: group }) =>
                provider ? (
                  <optgroup key={provider.id} label={provider.name}>
                    {group.map((m) => (
                      <option key={m.id} value={m.id}>
                        {modelLabel(m)}
                        {m.isDefault ? '（默认）' : ''}
                      </option>
                    ))}
                  </optgroup>
                ) : null,
              )}
            </select>

            {/* 任务类型（批4a 能力自动路由信号；general = 不路由走默认锚） */}
            <label className="field-label mt-4" htmlFor="task-type">
              任务类型（能力自动路由信号；所选供应商无对应能力模型时运行侧显式报错）
            </label>
            <select
              id="task-type"
              aria-label="任务类型"
              className="form-control"
              value={settings?.taskType ?? 'general'}
              onChange={(e) =>
                setSettings((s) => ({
                  ...(s ?? EMPTY_SETTINGS),
                  taskType: e.target.value === 'general' ? null : e.target.value,
                }))
              }
            >
              {TASK_TYPES.map((t) => (
                <option key={t} value={t}>
                  {TASK_TYPE_LABELS[t] ?? t}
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
