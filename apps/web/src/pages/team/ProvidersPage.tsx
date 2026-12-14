// 模型供应商管理（FE3 · 团队域）：CRUD + 连通性探针 + 可见性/共享管理。
// 隔离口径同 FE2（owner 硬性标准）：teamId 锚 = currentTeam、全查询携 teamId、
// 无团队上下文空态不发请求；同名跨团队天然隔离（(team_id, name) 团队域唯一）。
// 后端 P1 已全绿零改动（§4.1 矩阵：写 = provider:manage ∨ 属主/editor，服务端行级判定；
// 前端按钮显隐以 provider:manage 码为准）。门控：provider:read / provider:manage。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { GrantDto, ModelCapabilities, ModelDto, ProviderDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { UserSelector } from '@/components/UserSelector';

const PROTOCOL_LABEL: Record<number, string> = { 1: 'OpenAI 兼容', 2: 'Anthropic' };

interface ModelForm {
  id: string | null;
  modelKey: string;
  displayName: string;
  contextWindow: string;
  maxOutput: string;
  thinking: boolean;
  vision: boolean;
  tags: string[];
  isDefault: boolean;
}
// 用途标签受控词表（批4a 终版四值；词表外后端 1001 拒绝——前端 checkbox 天然受控）
const TAG_VALUES = ['complex', 'vision', 'compaction', 'simple'] as const;
const TAG_TEXT: Record<string, string> = { complex: '复杂任务', vision: '视觉', compaction: '压缩摘要', simple: '简单任务' };

interface ProviderForm {
  name: string;
  protocol: number;
  baseUrl: string;
  apiKey: string;
  enabled: boolean;
}

const EMPTY_FORM: ProviderForm = { name: '', protocol: 1, baseUrl: '', apiKey: '', enabled: true };

export function ProvidersPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // 隔离锚 = 当前团队上下文（切换器状态），同 FE2 口径
  const teamId = me?.teams.find((t) => t.id === currentTeam?.id)?.id ?? currentTeam?.id ?? null;

  const [providers, setProviders] = useState<ProviderDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<ProviderDto | null>(null);
  const [form, setForm] = useState<ProviderForm>(EMPTY_FORM);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [removing, setRemoving] = useState<ProviderDto | null>(null);
  const [probing, setProbing] = useState<string | null>(null);
  // 模型管理（批4b：tags 受控词表表单 + ModelUpsert；供应商维度隔离——只列 editing.id 的模型）
  const emptyModelForm: ModelForm = {
    id: null,
    modelKey: '',
    displayName: '',
    contextWindow: '128000',
    maxOutput: '8192',
    thinking: false,
    vision: false,
    tags: [],
    isDefault: false,
  };
  const [models, setModels] = useState<ModelDto[] | null>(null);
  const [modelModal, setModelModal] = useState(false);
  // 模型管理弹窗 Tab 分区（FE2-05 观感修复）：清单与表单不同屏，消除「清单+长表单堆叠」
  const [modelTab, setModelTab] = useState<'list' | 'form'>('list');
  const [modelForm, setModelForm] = useState<ModelForm>(emptyModelForm);
  const [modelError, setModelError] = useState<string | null>(null);
  // 共享管理（编辑弹窗内）：可见性 1 团队可见 / 2 私有 + 授权清单
  const [visibility, setVisibility] = useState<1 | 2>(1);
  // 安全约束（QA 缺口 2 落地前）：可见性无回读端点，radio 默认值不代表行真实状态——
  // 仅用户显式切换后才随保存下发，防止「私有行只加授权点保存」被静默放大为团队可见
  const [visibilityDirty, setVisibilityDirty] = useState(false);
  const [grants, setGrants] = useState<GrantDto[]>([]);
  const [people, setPeople] = useState<{ userId: string; label: string }[]>([]);
  const [grantTarget, setGrantTarget] = useState('');
  const [grantRelation, setGrantRelation] = useState<'viewer' | 'editor'>('viewer');

  const canManage = currentTeam?.perms.includes('provider:manage') ?? false;

  /** 行级操作显隐（缺口 1 消费）：provider:manage 码 ∨ 属主 ∨ editor（§4.1 矩阵行级面）。 */
  const rowEditable = (p: ProviderDto): boolean =>
    canManage || p.myRelation === 'owner' || p.myRelation === 'editor';

  const load = useCallback(() => {
    if (!teamId) return;
    void client
      .listProviders(teamId)
      .then((rows) => {
        setLoadError(null);
        setProviders(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '供应商清单加载失败');
        setProviders([]);
      });
  }, [client, teamId]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = providers ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (p) =>
        p.name.toLowerCase().includes(k) ||
        p.baseUrl.toLowerCase().includes(k) ||
        p.keySuffix.toLowerCase().includes(k),
    );
  }, [providers, keyword]);

  const pager = useClientPage(filtered);

  const columns: Column<ProviderDto>[] = [
    {
      key: 'name',
      header: '供应商',
      className: 'min-w-[180px]',
      titleOf: (p) => p.name,
      render: (p) => <span className="cell-title">{p.name}</span>,
    },
    {
      key: 'protocol',
      header: '协议',
      className: 'w-36 text-center',
      render: (p) => <Tag tone="accent">{PROTOCOL_LABEL[p.protocol] ?? String(p.protocol)}</Tag>,
    },
    {
      key: 'baseUrl',
      header: 'Base URL',
      className: 'min-w-[220px]',
      titleOf: (p) => p.baseUrl,
      render: (p) => <span className="cell-muted truncate">{p.baseUrl || '—'}</span>,
    },
    {
      key: 'keySuffix',
      header: '密钥',
      className: 'w-32',
      render: (p) =>
        p.keySuffix ? (
          <span className="cell-muted">…{p.keySuffix}</span>
        ) : (
          <span className="text-xs text-[var(--muted)]">未配置</span>
        ),
    },
    {
      key: 'visibility',
      header: '可见性',
      className: 'w-28 text-center',
      render: (p) => (p.visibility === 2 ? <Tag tone="neutral">私有</Tag> : <Tag tone="success">团队可见</Tag>),
    },
    {
      key: 'enabled',
      header: '状态',
      className: 'w-24 text-center',
      render: (p) => (p.enabled ? <Tag tone="success">启用</Tag> : <Tag tone="danger">已停用</Tag>),
    },
    {
      key: 'actions',
      header: '操作',
      className: 'w-40 text-center',
      render: (p) =>
        rowEditable(p) ? (
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="search"
              label="探测连通性"
              disabled={probing === p.id}
              onClick={() => void probe(p)}
            />
            <IconBtn
              icon="power"
              label={p.enabled ? '停用' : '启用'}
              tone={p.enabled ? 'danger' : 'success'}
              onClick={() => void toggleEnabled(p)}
            />
            <IconBtn
              icon="pencil"
              label="编辑"
              onClick={() => {
                setEditing(p);
                setForm({
                  name: p.name,
                  protocol: p.protocol,
                  baseUrl: p.baseUrl,
                  apiKey: '',
                  enabled: p.enabled,
                });
                setDialogError(null);
                // 缺口 2 消费：可见性默认值取行真实状态（visibility 回读字段）
                setVisibility(p.visibility === 2 ? 2 : 1);
                setVisibilityDirty(false);
                void openSharing(p);
              }}
            />
            <IconBtn icon="archive" label="模型" onClick={() => void openModels(p)} />
            <IconBtn icon="trash" label="删除" tone="danger" onClick={() => setRemoving(p)} />
          </span>
        ) : (
          <span className="text-xs text-[var(--muted)]">只读</span>
        ),
    },
  ];

  const probe = async (p: ProviderDto) => {
    if (!teamId || probing) return;
    setProbing(p.id);
    try {
      const r = await client.probeProvider(teamId, p.id);
      if (r.ok) {
        toast.success(`「${p.name}」连通正常${r.models.length > 0 ? `，可达模型 ${r.models.length} 个` : ''}`);
      } else {
        toast.error(`「${p.name}」探测失败：${r.message}`);
      }
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '探测失败');
    } finally {
      setProbing(null);
    }
  };

  const toggleEnabled = async (p: ProviderDto) => {
    if (!teamId || submitting) return;
    setSubmitting(true);
    try {
      await client.updateProvider(teamId, p.id, { enabled: !p.enabled });
      toast.success(`供应商「${p.name}」已${p.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  /** 模型管理数据装载（供应商维度隔离：只列 editing.id 的模型）。 */
  const openModels = async (p: ProviderDto) => {
    if (!teamId) return;
    setEditing(p);
    try {
      const rows = await client.listModels(teamId);
      setModels(rows.filter((m) => m.providerId === p.id));
      setModelModal(true);
      setModelTab('list');
      setModelError(null);
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '模型清单加载失败');
    }
  };

  const saveModel = async () => {
    if (!teamId || !editing || submitting) return;
    setModelError(null);
    const cw = Number(modelForm.contextWindow);
    const mo = Number(modelForm.maxOutput);
    if (modelForm.modelKey.trim().length === 0 || modelForm.displayName.trim().length === 0) {
      setModelError('modelKey 与显示名必填');
      return;
    }
    setSubmitting(true);
    try {
      // wire JSON 走 number（serde u64 接受 JSON number；生成物类型标 bigint 是 ts-rs
      // 映射口径，运行时BigInt实例进 JSON.stringify 会炸「Do not know how to serialize
      // a BigInt」——QA-DEF-P2-02 修复点），非法输入回落 0
      const caps = {
        contextWindow: Number.isFinite(cw) && cw > 0 ? cw : 0,
        thinking: modelForm.thinking,
        vision: modelForm.vision,
        maxOutput: Number.isFinite(mo) && mo > 0 ? mo : 0,
        tags: modelForm.tags,
      } as unknown as ModelCapabilities;
      const body = {
        providerId: editing.id,
        modelKey: modelForm.modelKey.trim(),
        displayName: modelForm.displayName.trim(),
        capabilities: caps,
        isDefault: modelForm.isDefault,
      };
      if (modelForm.id) {
        await client.updateModel(teamId, modelForm.id, body);
        toast.success(`模型「${modelForm.displayName.trim()}」已更新`);
      } else {
        await client.createModel(teamId, body);
        toast.success(`模型「${modelForm.displayName.trim()}」已创建`);
      }
      setModelTab('list');
      // 刷新当前供应商的模型清单
      const rows = await client.listModels(teamId);
      setModels(rows.filter((m) => m.providerId === editing.id));
    } catch (e: unknown) {
      // 词表外 tags → 1001（受控校验）等——服务端文案透出
      setModelError(e instanceof Error ? e.message : '保存模型失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const deleteModel = async (m: ModelDto) => {
    if (!teamId || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteModel(teamId, m.id);
      toast.success(`模型「${m.displayName || m.modelKey}」已删除`);
      setModels((rows) => (rows ?? []).filter((x) => x.id !== m.id));
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '删除模型失败');
    } finally {
      setSubmitting(false);
    }
  };

  const toggleModelTag = (tag: string) => {
    setModelForm((f) => ({
      ...f,
      tags: f.tags.includes(tag) ? f.tags.filter((t) => t !== tag) : [...f.tags, tag],
    }));
  };

  /** 共享管理数据装载（打开编辑弹窗时）：可见性探测 + 授权清单 + 团队成员（选人源）。 */
  const openSharing = async (p: ProviderDto) => {
    if (!teamId) return;
    try {
      // 可见性无回读端点（§4.3 只写）——列表行为即真相：能被全队看到的行用户自辨；
      // 弹窗内默认呈现「团队可见」，行私有由 owner 在共享区主动切换，切错可再切回
      setVisibility(1);
      setGrants(await client.listProviderGrants(teamId, p.id));
      const members = await client.listPeople(teamId);
      setPeople(
        members.map((m) => {
          const name = m.displayName || m.username || m.userId;
          return {
            userId: m.userId,
            label: m.username && m.username !== name ? `${name}（${m.username}）` : name,
          };
        }),
      );
    } catch {
      // 共享区数据加载失败不阻塞编辑（保存主表不受影响）
      setGrants([]);
    }
  };

  const submitCreate = async () => {
    if (!teamId || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createProvider(teamId, {
        name: form.name.trim(),
        protocol: form.protocol,
        baseUrl: form.baseUrl.trim(),
        apiKey: form.apiKey.trim() || null,
      });
      setCreating(false);
      setForm(EMPTY_FORM);
      toast.success(`供应商「${form.name.trim()}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建供应商失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async () => {
    if (!teamId || !editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      // PATCH 部分更新：apiKey 留空 = 不变更（服务端空串忽略语义）
      await client.updateProvider(teamId, editing.id, {
        name: form.name.trim(),
        protocol: form.protocol,
        baseUrl: form.baseUrl.trim(),
        apiKey: form.apiKey.trim() || undefined,
        enabled: form.enabled,
      });
      // 安全约束：仅用户显式切换过的可见性才随保存下发（visibility 无回读端点——
      // radio 默认值不代表行真实状态，未切换即下发会把私有行静默放大为团队可见）
      if (visibilityDirty) {
        await client.setProviderVisibility(teamId, editing.id, visibility);
      }
      setEditing(null);
      toast.success('供应商已更新');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '更新供应商失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!teamId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteProvider(teamId, removing.id);
      toast.success(`供应商「${removing.name}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '删除供应商失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  /** 授权添加（UserSelector 选人 + viewer/editor）；PUT 全量覆写语义——先并集再整体下发。 */
  const addGrant = async () => {
    if (!teamId || !editing || !grantTarget) return;
    const next: GrantDto[] = [
      ...grants.filter((g) => g.userId !== grantTarget),
      {
        userId: grantTarget,
        username: people.find((u) => u.userId === grantTarget)?.label ?? null,
        displayName: people.find((u) => u.userId === grantTarget)?.label ?? '',
        relation: grantRelation,
      },
    ];
    try {
      await client.putProviderGrants(
        teamId,
        editing.id,
        next.map((g) => ({ userId: g.userId, relation: g.relation })),
      );
      setGrants(next);
      setGrantTarget('');
      toast.success('授权已更新');
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '授权更新失败');
    }
  };

  const removeGrant = async (userId: string, relation: string) => {
    if (!teamId || !editing) return;
    try {
      await client.removeProviderGrant(teamId, editing.id, userId, relation);
      setGrants((g) => g.filter((x) => x.userId !== userId));
      toast.success('授权已移除');
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '授权移除失败');
    }
  };

  const formFields = (
    <div className="space-y-4">
      <ErrorBanner message={dialogError} />
      <Field label="名称" htmlFor="provider-name" hint="本团队内唯一；跨团队同名互不影响。">
        <input id="provider-name" className="form-control" value={form.name} onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))} placeholder="例如：OpenRouter" />
      </Field>
      <Field label="协议" htmlFor="provider-protocol">
        <select id="provider-protocol" className="form-control" value={form.protocol} onChange={(e) => setForm((f) => ({ ...f, protocol: Number(e.target.value) }))}>
          <option value={1}>OpenAI 兼容</option>
          <option value={2}>Anthropic</option>
        </select>
      </Field>
      <Field label="Base URL" htmlFor="provider-baseurl" hint="例如：https://openrouter.ai/api/v1">
        <input id="provider-baseurl" className="form-control font-mono text-xs" value={form.baseUrl} onChange={(e) => setForm((f) => ({ ...f, baseUrl: e.target.value }))} />
      </Field>
      <Field
        label="API Key"
        htmlFor="provider-apikey"
        hint={editing != null ? `留空 = 不变更（当前尾号 …${editing.keySuffix || '—'}）；服务端加密存储，列表只显示尾号。` : '服务端加密存储，列表只显示尾号。'}
      >
        <input id="provider-apikey" type="password" className="form-control font-mono text-xs" value={form.apiKey} onChange={(e) => setForm((f) => ({ ...f, apiKey: e.target.value }))} placeholder={editing != null ? '留空不变更' : 'sk-…'} />
      </Field>
      <label className="flex items-center gap-2 text-sm text-[var(--text)]">
        <input type="checkbox" checked={form.enabled} onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))} />
        创建即启用
      </label>
    </div>
  );

  const sharingFields = editing ? (
    <div className="space-y-3 border-t border-[var(--border)] pt-4">
      <div className="text-[13px] font-semibold text-[var(--text-h)]">共享与可见性</div>
      <Field label="可见性" htmlFor="provider-visibility" hint="团队可见 = 团队成员按 provider:read 可查看；私有 = 仅属主与被授权者。">
        <select
          id="provider-visibility"
          className="form-control"
          value={visibility}
          onChange={(e) => {
            setVisibility(Number(e.target.value) === 2 ? 2 : 1);
            setVisibilityDirty(true);
          }}
        >
          <option value={1}>团队可见</option>
          <option value={2}>私有</option>
        </select>
      </Field>
      <div className="text-[13px] font-semibold text-[var(--text-h)]">成员授权（{grants.length}）</div>
      <div className="space-y-1">
        {grants.length === 0 ? (
          <p className="text-xs text-[var(--muted)]">暂无单独授权；私有资源仅属主可见。</p>
        ) : (
          grants.map((g) => (
            <div key={`${g.userId}:${g.relation}`} className="flex items-center justify-between gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1.5">
              <span className="truncate text-[13px] text-[var(--text)]">
                {g.displayName || g.username || g.userId}
                <span className="ml-2 font-mono text-[10px] text-[var(--muted)]">{g.relation}</span>
              </span>
              <IconBtn icon="x" label="移除授权" tone="danger" onClick={() => void removeGrant(g.userId, g.relation)} />
            </div>
          ))
        )}
      </div>
      <Field label="添加授权" hint="从团队全体成员中选人（people 数据源，已授权者自动排除）。">
        <UserSelector
          candidates={people.map((u) => ({ userId: u.userId, username: null, displayName: u.label, roleId: '', roleCode: '', roleName: '', joinedAt: '' }))}
          exclude={grants.map((g) => g.userId)}
          value={grantTarget}
          onChange={setGrantTarget}
          emptyText="团队全体成员均已授权或无成员"
        />
      </Field>
      <div className="flex items-center gap-2">
        <select className="form-control w-auto" value={grantRelation} onChange={(e) => setGrantRelation(e.target.value === 'editor' ? 'editor' : 'viewer')} aria-label="授权级别">
          <option value="viewer">viewer（可查看）</option>
          <option value="editor">editor（可编辑）</option>
        </select>
        <button type="button" className="btn-plain" disabled={!grantTarget} onClick={() => void addGrant()}>
          添加授权
        </button>
      </div>
    </div>
  ) : null;

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>模型供应商</h2>
          {currentTeam ? <Tag tone="accent">{currentTeam.name}</Tag> : null}
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 返回列表
          </Link>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col px-6 py-5">
        <ErrorBanner message={loadError} />
        <Toolbar
          left={
            <>
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索名称、URL 或密钥尾号…" />
              <Tag tone="accent">共 {providers?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="provider:manage" scope="team">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建供应商
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={teamId ? (providers === null ? null : pager.pageRows) : []}
          rowKey={(p) => p.id}
          empty={
            <EmptyState
              icon="archive"
              title={keyword ? '没有匹配的供应商' : teamId ? '本团队暂无供应商' : '选择租户与团队后查看'}
              hint={
                keyword
                  ? '换个关键词试试'
                  : teamId
                    ? '点击右上角「新建供应商」接入模型服务；配置后本团队的模型清单即可在会话设置中选择'
                    : '在顶部切换器选择租户与团队后管理本团队的模型供应商'
              }
              action={
                !keyword && teamId ? (
                  <RequirePerm code="provider:manage" scope="team">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建供应商
                    </button>
                  </RequirePerm>
                ) : undefined
              }
            />
          }
        />
        <Pagination
          total={pager.total}
          page={pager.page}
          pageSize={pager.pageSize}
          onPageChange={pager.setPage}
          onPageSizeChange={(s) => pager.setPageSize(s)}
        />
      </main>

      <Modal
        open={creating}
        title="新建供应商"
        onClose={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitCreate()}>
            {submitting ? '创建中…' : '创建'}
          </button>
        }
      >
        {formFields}
      </Modal>

      <Modal
        open={editing != null}
        title={`编辑供应商 — ${editing?.name ?? ''}`}
        onClose={() => setEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitEdit()}>
            保存
          </button>
        }
      >
        {formFields}
        {sharingFields}
      </Modal>

      <ConfirmDialog
        open={removing != null}
        title="删除供应商"
        message={`删除「${removing?.name}」？其模型清单将随之不可用，依赖该供应商的会话需重新选择模型；不可恢复。`}
        confirmText="确认删除"
        danger
        submitting={submitting}
        onConfirm={() => void submitRemove()}
        onClose={() => setRemoving(null)}
      />

      {/* 批4b：模型管理弹窗（Tab 分区：清单/表单不同屏——QA-DEF-P2-05 观感修复；
          供应商维度隔离；tags 受控词表 checkbox；capability 数值走 JSON number） */}
      <Modal
        open={modelModal}
        title={`模型管理 — ${editing?.name ?? ''}`}
        onClose={() => {
          setModelModal(false);
          setModelForm(emptyModelForm);
        }}
        footer={null}
      >
        <div className="mb-3 flex gap-1 border-b border-[var(--border)]">
          {(['list', 'form'] as const).map((t) => (
            <button
              key={t}
              type="button"
              className={`cursor-pointer border-b-2 px-3 py-1.5 text-[13px] transition-colors ${
                modelTab === t
                  ? 'border-[var(--accent)] font-medium text-[var(--accent)]'
                  : 'border-transparent text-[var(--muted)] hover:text-[var(--text)]'
              }`}
              onClick={() => {
                setModelTab(t);
                if (t === 'list') setModelForm(emptyModelForm);
              }}
            >
              {t === 'list' ? '模型清单' : '新建 / 编辑'}
            </button>
          ))}
        </div>
        {modelTab === 'list' ? (
          <div className="space-y-2">
            {(models ?? []).length === 0 ? (
              <p className="py-4 text-center text-xs text-[var(--muted)]">
                暂无模型；探针可达的上游模型也可在「新建模型」页手工登记。
              </p>
            ) : (
              (models ?? []).map((m) => (
                <div
                  key={m.id}
                  className="flex items-center justify-between gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1.5"
                >
                  <div className="min-w-0">
                    <div className="truncate text-[13px] text-[var(--text)]">
                      {m.displayName || m.modelKey}
                      {m.isDefault ? <span className="ml-2 align-middle"><Tag tone="accent">默认锚</Tag></span> : null}
                    </div>
                    <div className="truncate font-mono text-[10px] text-[var(--muted)]">
                      {m.modelKey} · ctx {m.capabilities.contextWindow} · out {m.capabilities.maxOutput}
                      {m.capabilities.tags.length > 0 ? ` · ${m.capabilities.tags.map((t) => TAG_TEXT[t] ?? t).join('/')}` : ''}
                    </div>
                  </div>
                  <span className="inline-flex shrink-0 gap-1">
                    <IconBtn
                      icon="pencil"
                      label="编辑"
                      onClick={() => {
                        setModelForm({
                          id: m.id,
                          modelKey: m.modelKey,
                          displayName: m.displayName,
                          contextWindow: String(m.capabilities.contextWindow),
                          maxOutput: String(m.capabilities.maxOutput),
                          thinking: m.capabilities.thinking,
                          vision: m.capabilities.vision,
                          tags: [...m.capabilities.tags],
                          isDefault: m.isDefault,
                        });
                        setModelError(null);
                        setModelTab('form');
                      }}
                    />
                    <IconBtn icon="trash" label="删除" tone="danger" onClick={() => void deleteModel(m)} />
                  </span>
                </div>
              ))
            )}
            <div className="pt-2">
              <button
                type="button"
                className="btn-primary"
                onClick={() => {
                  setModelForm(emptyModelForm);
                  setModelTab('form');
                }}
              >
                新建模型
              </button>
            </div>
          </div>
        ) : (
          <div className="space-y-3 pt-1">
            <ErrorBanner message={modelError} />
            <div className="grid grid-cols-2 gap-3">
              <Field label="modelKey" htmlFor="model-key" hint="上游模型标识（如 glm-5.3-flash），与代理/网关侧实际模型名核对一致。">
                <input
                  id="model-key"
                  className="form-control font-mono text-xs"
                  value={modelForm.modelKey}
                  disabled={modelForm.id != null}
                  onChange={(e) => setModelForm((f) => ({ ...f, modelKey: e.target.value }))}
                />
              </Field>
              <Field label="显示名" htmlFor="model-display">
                <input
                  id="model-display"
                  className="form-control"
                  value={modelForm.displayName}
                  onChange={(e) => setModelForm((f) => ({ ...f, displayName: e.target.value }))}
                />
              </Field>
              <Field label="上下文窗口" htmlFor="model-ctx">
                <input
                  id="model-ctx"
                  className="form-control font-mono text-xs"
                  value={modelForm.contextWindow}
                  onChange={(e) => setModelForm((f) => ({ ...f, contextWindow: e.target.value }))}
                />
              </Field>
              <Field label="最大输出" htmlFor="model-maxout">
                <input
                  id="model-maxout"
                  className="form-control font-mono text-xs"
                  value={modelForm.maxOutput}
                  onChange={(e) => setModelForm((f) => ({ ...f, maxOutput: e.target.value }))}
                />
              </Field>
            </div>
            <div className="flex flex-wrap items-center gap-4 text-sm text-[var(--text)]">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={modelForm.thinking}
                  onChange={(e) => setModelForm((f) => ({ ...f, thinking: e.target.checked }))}
                />
                思考
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={modelForm.vision}
                  onChange={(e) => setModelForm((f) => ({ ...f, vision: e.target.checked }))}
                />
                视觉
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={modelForm.isDefault}
                  onChange={(e) => setModelForm((f) => ({ ...f, isDefault: e.target.checked }))}
                />
                设为默认锚
              </label>
            </div>
            <Field label="用途标签（受控四值，词表外后端 1001）">
              <div className="flex flex-wrap gap-1.5">
                {TAG_VALUES.map((t) => (
                  <button
                    key={t}
                    type="button"
                    className={`cursor-pointer rounded-full border px-2.5 py-0.5 text-xs transition-colors ${
                      modelForm.tags.includes(t)
                        ? 'border-[rgba(56,189,248,0.3)] bg-[var(--accent-dim)] text-[var(--accent)]'
                        : 'border-[var(--border)] text-[var(--muted)] hover:bg-[rgba(56,189,248,0.07)]'
                    }`}
                    onClick={() => toggleModelTag(t)}
                  >
                    {TAG_TEXT[t] ?? t}
                  </button>
                ))}
              </div>
            </Field>
            <div className="flex justify-end gap-2 pt-1">
              <button
                type="button"
                className="btn-plain"
                onClick={() => {
                  setModelForm(emptyModelForm);
                  setModelTab('list');
                }}
              >
                返回清单
              </button>
              <button
                type="button"
                className="btn-primary"
                disabled={submitting}
                onClick={() => void saveModel()}
              >
                {submitting ? '保存中…' : modelForm.id ? '保存模型' : '创建模型'}
              </button>
            </div>
          </div>
        )}
      </Modal>

      {probing ? (
        <div className="pointer-events-none fixed bottom-6 right-6 flex items-center gap-2 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-4 py-2 text-sm text-[var(--muted)] shadow-[var(--shadow)]">
          探测中…
        </div>
      ) : null}
    </div>
  );
}
