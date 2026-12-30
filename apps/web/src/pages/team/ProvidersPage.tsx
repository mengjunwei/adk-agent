// 模型供应商管理（FE3 · 团队域 →批5-1 antd 换装）：CRUD + 连通性探针 + 可见性/共享管理。
// 隔离口径同 FE2（owner 硬性标准）：teamId 锚 = currentTeam、全查询携 teamId、
// 无团队上下文空态不发请求；同名跨团队天然隔离（(team_id, name) 团队域唯一）。
// 后端 P1 已全绿零改动（§4.1 矩阵：写 = provider:manage ∨ 属主/editor，服务端行级判定；
// 前端按钮显隐以 provider:manage 码为准）。门控：provider:read / provider:manage。
// 批5-1 表单内原生 select/textarea/checkbox 保留（批5-2 随 Form 迁移换 antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Collapse, Form, Input, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { GrantDto, ModelCapabilities, ModelDto, ProviderDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { useOwnershipView } from '@/auth/ownershipView';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { FilterBar, matchStatus, type StatusFilter } from '@/components/FilterBar';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';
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

export function ProvidersPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // GLOBALVIEW 二期：归属列数据驱动显隐 + 行级写码判定（聚合行跨团队）
  const hasTeams = (me?.teams.length ?? 0) > 0;
  // 归属判定件（item 45 FE-1 单源化）：三档旗标 + 行内 join 消费共享 hook
  const { multiTeam, multiTenant, teamNameOf, tenantNameOf } = useOwnershipView();
  const rowHasPerm = (tid: string, code: string) =>
    me?.teams.find((t) => t.id === tid)?.perms.includes(code) ?? false;
  const pickInitialTeamId = (): string | undefined => {
    const teams = me?.teams ?? [];
    let last: string | null = null;
    try {
      last = localStorage.getItem('adk.lastResourceTeamId');
    } catch {
      // 存储不可用忽略
    }
    if (last && teams.some((x) => x.id === last)) return last;
    const cur = currentTeam?.id;
    if (cur && teams.some((x) => x.id === cur)) return cur;
    return teams[0]?.id;
  };

  const [providers, setProviders] = useState<ProviderDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');  // 批5-4 筛选升级：状态 + 页面专属筛选（AND 叠加关键词，前端过滤）
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('');
  const [protocolFilter, setProtocolFilter] = useState<number | ''>('');

  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<ProviderDto | null>(null);
  const [providerForm] = Form.useForm<{ name: string; baseUrl?: string; apiKey?: string; visibility?: 1 | 2; teamId?: string }>();
  const [protocol, setProtocol] = useState(1);
  const [enabled, setEnabled] = useState(true);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [removing, setRemoving] = useState<ProviderDto | null>(null);
  // 删除影响面（QA-DEF-P2-09）：null = 统计中；数组 = 绑定会话清单（空数组 = 无绑定）
  const [removingBindings, setRemovingBindings] = useState<
    Array<{ id: string; title: string; lastActiveAt: string }> | null
  >(null);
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
  // 共享管理（编辑弹窗内）：可见性值由 Form 持有（QA-DEF-P2-08 入 Form.Item 体系）+
  // 授权清单；visibilityDirty 门控保留——可见性无回读端点，仅显式切换才随保存下发
  const [visibilityDirty, setVisibilityDirty] = useState(false);
  const [grants, setGrants] = useState<GrantDto[]>([]);
  const [people, setPeople] = useState<{ userId: string; label: string }[]>([]);
  const [grantTarget, setGrantTarget] = useState('');
  const [grantRelation, setGrantRelation] = useState<'viewer' | 'editor'>('viewer');

  // 编辑预填（Form 挂载后注入——destroyOnHidden 下弹窗未挂载时 setFieldsValue 不落）
  useEffect(() => {
    if (editing) {
      providerForm.setFieldsValue({
        name: editing.name,
        baseUrl: editing.baseUrl,
        apiKey: '',
        visibility: editing.visibility === 2 ? 2 : 1, // 缺口 2 消费：默认值取行真实状态
      });
    }
  }, [editing, providerForm]);

  /** 行级操作显隐（缺口 1 消费 + GLOBALVIEW 聚合面）：行内团队 provider:manage 码
   * ∨ 属主 ∨ editor（§4.1 矩阵行级面；跨团队行不再受当前团队码误杀，服务端实闸兜底）。 */
  const rowEditable = (p: ProviderDto): boolean =>
    rowHasPerm(p.teamId, 'provider:manage') || p.myRelation === 'owner' || p.myRelation === 'editor';

  // GLOBALVIEW 二期：聚合数据面（me 未装载前不发请求）
  const load = useCallback(() => {
    if (!me) return;
    void client
      .listAllProviders()
      .then((rows) => {
        setLoadError(null);
        setProviders(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '供应商清单加载失败');
        setProviders([]);
      });
  }, [client, me]);

  useEffect(() => {
    load();
  }, [load]);

  // 弹窗开时注入初始团队（destroyOnHidden 重挂载后 effect 注入——initialValue 跨重挂载不刷新）
  useEffect(() => {
    if (creating) providerForm.setFieldValue('teamId', pickInitialTeamId());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [creating, providerForm]);

  const filtered = useMemo(() => {
    const rows = providers ?? [];
    const k = keyword.trim().toLowerCase();
    // 批5-4：关键词（名称/URL/密钥尾号模糊）+ 状态 + 协议 AND 叠加
    return rows.filter(
      (p) =>
        (!k ||
          p.name.toLowerCase().includes(k) ||
          p.baseUrl.toLowerCase().includes(k) ||
          p.keySuffix.toLowerCase().includes(k)) &&
        matchStatus(statusFilter, p.enabled) &&
        (protocolFilter === '' || p.protocol === protocolFilter),
    );
  }, [providers, keyword, statusFilter, protocolFilter]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<ProviderDto> = [
    {
      title: '供应商',
      dataIndex: 'name',
      ellipsis: true,
      render: (_, p) => <span className="cell-title">{p.name}</span>,
    },
    {
      title: '协议',
      dataIndex: 'protocol',
      width: 144,
      align: 'center',
      render: (_, p) => <Tag color="processing">{PROTOCOL_LABEL[p.protocol] ?? String(p.protocol)}</Tag>,
    },
    {
      title: 'Base URL',
      dataIndex: 'baseUrl',
      ellipsis: { showTitle: true },
      render: (_, p) => <span className="cell-muted truncate">{p.baseUrl || '—'}</span>,
    },
    {
      title: '密钥',
      dataIndex: 'keySuffix',
      width: 128,
      render: (_, p) =>
        p.keySuffix ? (
          <span className="cell-muted">…{p.keySuffix}</span>
        ) : (
          <span className="text-xs text-[var(--muted)]">未配置</span>
        ),
    },
    // 归属列（GLOBALVIEW 二期）：数据驱动显隐——多团队才显团队列、多租户才显租户列
    ...(multiTeam
      ? [
          {
            title: '团队',
            dataIndex: 'teamId',
            width: 150,
            ellipsis: true,
            render: (_: unknown, p: ProviderDto) => <span className="cell-muted">{teamNameOf(p.teamId)}</span>,
          },
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            dataIndex: 'teamId',
            width: 150,
            ellipsis: true,
            render: (_: unknown, p: ProviderDto) => <span className="cell-muted">{tenantNameOf(p.teamId)}</span>,
          },
        ]
      : []),
    {
      title: '可见性',
      dataIndex: 'visibility',
      width: 112,
      align: 'center',
      render: (_, p) => (p.visibility === 2 ? <Tag>私有</Tag> : <Tag color="success">团队可见</Tag>),
    },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 96,
      align: 'center',
      render: (_, p) => (p.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>),
    },
    {
      title: '操作',
      key: 'actions',
      width: 200,
      align: 'center',
      render: (_, p) =>
        rowEditable(p) ? (
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title="探测连通性"
              aria-label="探测连通性"
              disabled={probing === p.id}
              icon={<Icon name="search" size={15} />}
              onClick={() => void probe(p)}
            />
            <Button
              type="text"
              size="small"
              danger={p.enabled}
              title={p.enabled ? '停用' : '启用'}
              aria-label={p.enabled ? '停用' : '启用'}
              icon={<Icon name="power" size={15} />}
              onClick={() => void toggleEnabled(p)}
            />
            <Button
              type="text"
              size="small"
              title="编辑"
              aria-label="编辑"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setEditing(p);
                setProtocol(p.protocol);
                setEnabled(p.enabled);
                setDialogError(null);
                // 缺口 2 消费：可见性默认值取行真实状态（visibility 回读字段——
                // Form 挂载后由下方 useEffect 统一 setFieldsValue 注入）
                setVisibilityDirty(false);
                void openSharing(p);
              }}
            />
            <Button
              type="text"
              size="small"
              title="模型"
              aria-label="模型"
              icon={<Icon name="layers" size={15} />}
              onClick={() => void openModels(p)}
            />
            <Button
              type="text"
              size="small"
              danger
              title="删除"
              aria-label="删除"
              icon={<Icon name="trash" size={15} />}
              onClick={() => {
                setRemoving(p);
                setRemovingBindings(null);
                // 删除影响面统计（QA-DEF-P2-09）：失败降级为无计数基础确认（不阻塞删除）
                void client
                  .listProviderBoundSessions(p.teamId, p.id)
                  .then(setRemovingBindings)
                  .catch(() => setRemovingBindings([]));
              }}
            />
          </span>
        ) : (
          <span className="text-xs text-[var(--muted)]">只读</span>
        ),
    },
  ];

  const probe = async (p: ProviderDto) => {
    if (probing) return;
    setProbing(p.id);
    try {
      const r = await client.probeProvider(p.teamId, p.id);
      if (r.ok) {
        msg.success(`「${p.name}」连通正常${r.models.length > 0 ? `，可达模型 ${r.models.length} 个` : ''}`);
      } else {
        msg.error(`「${p.name}」探测失败：${r.message}`);
      }
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '探测失败');
    } finally {
      setProbing(null);
    }
  };

  const toggleEnabled = async (p: ProviderDto) => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await client.updateProvider(p.teamId, p.id, { enabled: !p.enabled });
      msg.success(`供应商「${p.name}」已${p.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  /** 模型管理数据装载（供应商维度隔离：只列 editing.id 的模型）。 */
  const openModels = async (p: ProviderDto) => {
    setEditing(p);
    try {
      const rows = await client.listModels(p.teamId);
      setModels(rows.filter((m) => m.providerId === p.id));
      setModelModal(true);
      setModelTab('list');
      setModelError(null);
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '模型清单加载失败');
    }
  };

  const saveModel = async () => {
    if (!editing || submitting) return;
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
        await client.updateModel(editing.teamId, modelForm.id, body);
        msg.success(`模型「${modelForm.displayName.trim()}」已更新`);
      } else {
        await client.createModel(editing.teamId, body);
        msg.success(`模型「${modelForm.displayName.trim()}」已创建`);
      }
      setModelTab('list');
      // 刷新当前供应商的模型清单
      const rows = await client.listModels(editing.teamId);
      setModels(rows.filter((m) => m.providerId === editing.id));
    } catch (e: unknown) {
      // 词表外 tags → 1001（受控校验）等——服务端文案透出
      setModelError(e instanceof Error ? e.message : '保存模型失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const deleteModel = async (m: ModelDto) => {
    if (!editing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteModel(editing.teamId, m.id);
      msg.success(`模型「${m.displayName || m.modelKey}」已删除`);
      setModels((rows) => (rows ?? []).filter((x) => x.id !== m.id));
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除模型失败');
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

  /** 共享管理数据装载（打开编辑弹窗时）：授权清单 + 团队成员（选人源）。 */
  const openSharing = async (p: ProviderDto) => {
    try {
      // 可见性无回读端点（§4.3 只写）——默认值由编辑预填 useEffect 取行真实状态注入
      setGrants(await client.listProviderGrants(p.teamId, p.id));
      const members = await client.listPeople(p.teamId);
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

  const submitCreate = async (values: { name: string; baseUrl?: string; apiKey?: string; teamId?: string }) => {
    const tid = values.teamId ?? me?.teams[0]?.id ?? null;
    if (!tid || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createProvider(tid, {
        name: values.name.trim(),
        protocol,
        baseUrl: values.baseUrl?.trim() ?? '',
        apiKey: values.apiKey?.trim() || null,
      });
      // GLOBALVIEW：记忆上次创建团队（跨资源类共享键）
      try {
        localStorage.setItem('adk.lastResourceTeamId', tid);
      } catch {
        // 存储不可用忽略
      }
      setCreating(false);
      providerForm.resetFields();
      setProtocol(1);
      setEnabled(true);
      msg.success(`供应商「${values.name.trim()}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建供应商失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async (values: { name: string; baseUrl?: string; apiKey?: string; visibility?: 1 | 2 }) => {
    if (!editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      // PATCH 部分更新：apiKey 留空 = 不变更（服务端空串忽略语义）
      await client.updateProvider(editing.teamId, editing.id, {
        name: values.name.trim(),
        protocol,
        baseUrl: values.baseUrl?.trim() ?? '',
        apiKey: values.apiKey?.trim() || undefined,
        enabled,
      });
      // 安全约束：仅用户显式切换过的可见性才随保存下发（visibility 无回读端点——
      // 默认值不代表行真实状态，未切换即下发会把私有行静默放大为团队可见）
      if (visibilityDirty) {
        await client.setProviderVisibility(editing.teamId, editing.id, values.visibility === 2 ? 2 : 1);
      }
      setEditing(null);
      msg.success('供应商已更新');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '更新供应商失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteProvider(removing.teamId, removing.id);
      // QA-DEF-P2-09：成功提示带影响数（会话保留，运行时提示重选供应商）
      const bound = removingBindings?.length ?? 0;
      msg.success(
        `供应商「${removing.name}」已删除${bound > 0 ? `（影响 ${bound} 个会话，运行时需重选供应商）` : ''}`,
      );
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除供应商失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  /** 授权添加（UserSelector 选人 + viewer/editor）；PUT 全量覆写语义——先并集再整体下发。 */
  const addGrant = async () => {
    if (!editing || !grantTarget) return;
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
        editing.teamId,
        editing.id,
        next.map((g) => ({ userId: g.userId, relation: g.relation })),
      );
      setGrants(next);
      setGrantTarget('');
      msg.success('授权已更新');
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '授权更新失败');
    }
  };

  const removeGrant = async (userId: string, relation: string) => {
    if (!editing) return;
    try {
      await client.removeProviderGrant(editing.teamId, editing.id, userId, relation);
      setGrants((g) => g.filter((x) => x.userId !== userId));
      msg.success('授权已移除');
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '授权移除失败');
    }
  };

  const formFields = (
    <div className="space-y-4">
      {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
      {editing == null && (me?.teams.length ?? 0) > 0 ? (
        // GLOBALVIEW：新建显式选目标团队（编辑不迁移团队故不渲染；单团队零负担隐藏）
        <Form.Item
          label="所属团队"
          name="teamId"
          hidden={(me?.teams.length ?? 0) <= 1}
          rules={[{ required: true, message: '请选择所属团队' }]}
          extra={multiTenant ? '供应商归属团队；跨租户时按「租户 / 团队」展示，默认记忆上次选择' : '供应商归属团队；默认记忆上次选择'}
        >
          <Select
            placeholder="选择供应商归属团队"
            options={(me?.teams ?? []).map((x) => ({
              value: x.id,
              label: multiTenant ? `${x.tenantName} / ${x.name}` : x.name,
            }))}
            onChange={(v: string) => {
              try {
                localStorage.setItem('adk.lastResourceTeamId', v);
              } catch {
                // 存储不可用忽略
              }
            }}
          />
        </Form.Item>
      ) : null}
      {/* QA-DEF-P2-08 提示瘦身：长解释收 label tooltip，字段行只留控件 */}
      <Form.Item label="名称" name="name" tooltip="所选团队内唯一；跨团队同名互不影响。" rules={[{ required: true, whitespace: true, message: '名称必填' }]}>
        <Input placeholder="例如：OpenRouter" />
      </Form.Item>
      <Form.Item label="协议">
        <Select
          className="w-full"
          virtual={false}
          value={protocol}
          onChange={(v) => setProtocol(v)}
          options={[
            { value: 1, label: 'OpenAI 兼容' },
            { value: 2, label: 'Anthropic' },
          ]}
        />
      </Form.Item>
      <Form.Item label="Base URL" name="baseUrl">
        <Input className="font-mono text-xs" placeholder="https://openrouter.ai/api/v1" />
      </Form.Item>
      <Form.Item
        label="API Key"
        name="apiKey"
        tooltip={editing != null ? `留空 = 不变更（当前尾号 …${editing.keySuffix || '—'}）；服务端加密存储，列表只显示尾号。` : '服务端加密存储，列表只显示尾号。'}
      >
        <Input type="password" className="font-mono text-xs" placeholder={editing != null ? '留空不变更' : 'sk-…'} />
      </Form.Item>
      {/* QA-DEF-P2-08 模式语义：编辑弹窗为「启用」（创建模式保留「创建即启用」） */}
      <Checkbox checked={enabled} onChange={(e) => setEnabled(e.target.checked)}>
        {editing != null ? '启用' : '创建即启用'}
      </Checkbox>
    </div>
  );

  const sharingFields = editing ? (
    <div className="space-y-3 border-t border-[var(--border)] pt-4">
      {/* QA-DEF-P2-08：共享区入 antd Form.Item 体系（与上半场同一视觉语言）+ 卡片化成员授权 */}
      <Form.Item
        label="可见性"
        name="visibility"
        tooltip="团队可见 = 团队成员按 provider:read 可查看；私有 = 仅属主与被授权者。"
      >
        <Select
          className="w-full"
          virtual={false}
          onChange={() => {
            // 安全约束（visibility 无回读端点）：仅显式切换才置脏，随保存下发
            setVisibilityDirty(true);
          }}
          options={[
            { value: 1, label: '团队可见' },
            { value: 2, label: '私有' },
          ]}
        />
      </Form.Item>
      <Form.Item label="成员授权">
        {grants.length === 0 ? (
          <p className="text-xs text-[var(--muted)]">暂无单独授权；私有资源仅属主可见。</p>
        ) : (
          <div className="mb-2 space-y-1">
            {grants.map((g) => (
              <div key={`${g.userId}:${g.relation}`} className="flex items-center justify-between gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] px-2.5 py-1.5">
                <span className="truncate text-[13px] text-[var(--text)]">
                  {g.displayName || g.username || g.userId}
                  <Tag className="ml-2" color={g.relation === 'editor' ? 'processing' : 'default'}>
                    {g.relation === 'editor' ? '可编辑' : '只读'}
                  </Tag>
                </span>
                <Button
                  type="text"
                  size="small"
                  danger
                  title="移除授权"
                  aria-label="移除授权"
                  icon={<Icon name="x" size={15} />}
                  onClick={() => void removeGrant(g.userId, g.relation)}
                />
              </div>
            ))}
          </div>
        )}
        {/* 选人一行三件：搜索（UserSelector）+ 级别 + 添加授权 */}
        <div className="flex items-center gap-2">
          <div className="min-w-0 flex-1">
            <UserSelector
              candidates={people.map((u) => ({ userId: u.userId, username: null, displayName: u.label, roleId: '', roleCode: '', roleName: '', joinedAt: '' }))}
              exclude={grants.map((g) => g.userId)}
              value={grantTarget}
              onChange={setGrantTarget}
              placeholder="搜索团队成员（已授权者自动排除）…"
              emptyText="团队全体成员均已授权或无成员"
              testId="provider-grant-selector"
            />
          </div>
          <Select
            aria-label="授权级别"
            className="w-24 shrink-0"
            virtual={false}
            value={grantRelation}
            onChange={(v) => setGrantRelation(v === 'editor' ? 'editor' : 'viewer')}
            options={[
              { value: 'viewer', label: '只读' },
              { value: 'editor', label: '可编辑' },
            ]}
          />
          <Button className="shrink-0" disabled={!grantTarget} onClick={() => void addGrant()}>
            添加授权
          </Button>
        </div>
      </Form.Item>
    </div>
  ) : null;

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>模型供应商</h2>
          {/* GLOBALVIEW 过渡兜底：多团队页头团队切换（单团队不渲染） */}
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 返回列表
          </Link>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col px-6 py-5">
        {loadError ? <Alert type="error" showIcon message={loadError} className="mb-3" /> : null}
        <Toolbar
          left={
            <FilterBar
              keyword={keyword}
              keywordPlaceholder="搜索名称、URL 或密钥尾号…"
              onKeywordChange={(v) => {
                setKeyword(v);
                pager.reset();
              }}
              status={statusFilter}
              onStatusChange={setStatusFilter}
              extra={
                <Select
                  aria-label="按协议筛选"
                  className="w-36"
                  virtual={false}
                  value={protocolFilter}
                  onChange={(v) => {
                    setProtocolFilter(typeof v === 'number' ? v : '');
                    pager.reset();
                  }}
                  options={[
                    { value: '', label: '全部协议' },
                    { value: 1, label: 'OpenAI 兼容' },
                    { value: 2, label: 'Anthropic' },
                  ]}
                />
              }
              resultCount={filtered.length}
            />
          }
          right={
            // item 45 FE-3：页头写钮并集判码（任一团队持 provider:manage，不系
            // currentTeam；行级操作本就 rowHasPerm 行锚，服务端实闸兜底）
            <RequirePerm permAny={['provider:manage']}>
              <Button type="primary" onClick={() => setCreating(true)}>
                新建供应商
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={hasTeams ? (providers === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={hasTeams ? providers === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="building"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的供应商' : hasTeams ? '暂无供应商' : '暂无可访问的团队'}
                  hint={
                    keyword
                      ? '换个关键词或调整筛选条件试试'
                      : hasTeams
                        ? '聚合展示你有权限的团队供应商；配置后模型清单即可在会话设置中选择'
                        : '供应商按所属团队聚合展示，加入团队后即可在此管理'
                  }
                  action={
                    !keyword && hasTeams ? (
                      // FE-3：空态行动钮与页头写钮同一链（并集判码），两处形态一致
                      <RequirePerm permAny={['provider:manage']}>
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建供应商
                        </Button>
                      </RequirePerm>
                    ) : undefined
                  }
                />              ),
            }}
          />
        </div>
        <Pager pager={pager} />
      </main>

      <Modal
        open={creating}
        title="新建供应商"
        width="min(680px, 94vw)"
        destroyOnHidden
        styles={{ body: { maxHeight: '60vh', overflowY: 'auto', paddingBottom: 20 } }}
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => providerForm.submit()}>
            创建
          </Button>
        }
      >
        <Form form={providerForm} layout="vertical" className="provider-form" onFinish={submitCreate}>{formFields}</Form>
      </Modal>

      <Modal
        open={editing != null}
        title={`编辑供应商 — ${editing?.name ?? ''}`}
        width="min(680px, 94vw)"
        destroyOnHidden
        styles={{ body: { maxHeight: '60vh', overflowY: 'auto', paddingBottom: 20 } }}
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => providerForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={providerForm} layout="vertical" className="provider-form" onFinish={submitEdit}>
          {formFields}
          {sharingFields}
        </Form>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        title="删除供应商"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <div className="space-y-2">
          <p className="text-sm leading-6 text-[var(--text)]">
            {`删除「${removing?.name}」？其模型清单将随之清空，不可恢复。`}
          </p>
          {/* QA-DEF-P2-09 删除影响面：计数 + 可展开明细 + 透明告知（不拦不偷偷换绑） */}
          {removingBindings == null ? (
            <p className="text-xs text-[var(--muted)]">正在统计绑定的会话…</p>
          ) : removingBindings.length > 0 ? (
            <>
              <Alert
                type="warning"
                showIcon
                message={`该供应商被 ${removingBindings.length} 个会话绑定`}
                description="删除后这些会话运行时会提示重新选择供应商（会话本身保留）。"
              />
              <Collapse
                size="small"
                items={[
                  {
                    key: 'bound-list',
                    label: `查看绑定会话明细（${removingBindings.length}）`,
                    children: (
                      <div className="space-y-1">
                        {removingBindings.map((s) => (
                          <div key={s.id} className="flex items-center justify-between gap-2 text-[13px]">
                            <span className="truncate">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                            <span className="cell-muted shrink-0 font-mono text-xs">
                              {formatTime(s.lastActiveAt)}
                            </span>
                          </div>
                        ))}
                      </div>
                    ),
                  },
                ]}
              />
            </>
          ) : null}
        </div>
      </Modal>

      {/* 批4b：模型管理弹窗（Tab 分区：清单/表单不同屏——QA-DEF-P2-05 观感修复；
          供应商维度隔离；tags 受控词表 checkbox；capability 数值走 JSON number） */}
      <Modal
        open={modelModal}
        title={`模型管理 — ${editing?.name ?? ''}`}
        width="min(680px, 94vw)"
        destroyOnHidden
        onCancel={() => {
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
                      {m.isDefault ? <span className="ml-2 align-middle"><Tag color="processing">默认锚</Tag></span> : null}
                    </div>
                    <div className="truncate font-mono text-[10px] text-[var(--muted)]">
                      {m.modelKey} · ctx {m.capabilities.contextWindow} · out {m.capabilities.maxOutput}
                      {m.capabilities.tags.length > 0 ? ` · ${m.capabilities.tags.map((t) => TAG_TEXT[t] ?? t).join('/')}` : ''}
                    </div>
                  </div>
                  <span className="inline-flex shrink-0 gap-1">
                    <Button
                      type="text"
                      size="small"
                      title="编辑"
                      aria-label="编辑"
                      icon={<Icon name="pencil" size={15} />}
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
                    <Button
                      type="text"
                      size="small"
                      danger
                      title="删除"
                      aria-label="删除"
                      icon={<Icon name="trash" size={15} />}
                      onClick={() => void deleteModel(m)}
                    />
                  </span>
                </div>
              ))
            )}
            <div className="pt-2">
              <Button
                type="primary"
                onClick={() => {
                  setModelForm(emptyModelForm);
                  setModelTab('form');
                }}
              >
                新建模型
              </Button>
            </div>
          </div>
        ) : (
          <div className="space-y-3 pt-1">
            {modelError ? <Alert type="error" showIcon message={modelError} /> : null}
            <div className="grid grid-cols-2 gap-3">
              <div className="space-y-1.5">
                <label className="field-label" htmlFor="model-key">
                  modelKey
                </label>
                <Input
                  id="model-key"
                  className="font-mono text-xs"
                  value={modelForm.modelKey}
                  disabled={modelForm.id != null}
                  onChange={(e) => setModelForm((f) => ({ ...f, modelKey: e.target.value }))}
                />
                <p className="text-sm leading-normal text-[var(--muted)]">上游模型标识（如 glm-5.3-flash），与代理/网关侧实际模型名核对一致。</p>
              </div>
              <div className="space-y-1.5">
                <label className="field-label" htmlFor="model-display">
                  显示名
                </label>
                <Input
                  id="model-display"
                  value={modelForm.displayName}
                  onChange={(e) => setModelForm((f) => ({ ...f, displayName: e.target.value }))}
                />
              </div>
              <div className="space-y-1.5">
                <label className="field-label" htmlFor="model-ctx">
                  上下文窗口
                </label>
                <Input
                  id="model-ctx"
                  className="font-mono text-xs"
                  value={modelForm.contextWindow}
                  onChange={(e) => setModelForm((f) => ({ ...f, contextWindow: e.target.value }))}
                />
              </div>
              <div className="space-y-1.5">
                <label className="field-label" htmlFor="model-maxout">
                  最大输出
                </label>
                <Input
                  id="model-maxout"
                  className="font-mono text-xs"
                  value={modelForm.maxOutput}
                  onChange={(e) => setModelForm((f) => ({ ...f, maxOutput: e.target.value }))}
                />
              </div>
            </div>
            <div className="flex flex-wrap items-center gap-4 text-sm text-[var(--text)]">
              <Checkbox checked={modelForm.thinking} onChange={(e) => setModelForm((f) => ({ ...f, thinking: e.target.checked }))}>
                思考
              </Checkbox>
              <Checkbox checked={modelForm.vision} onChange={(e) => setModelForm((f) => ({ ...f, vision: e.target.checked }))}>
                视觉
              </Checkbox>
              <Checkbox checked={modelForm.isDefault} onChange={(e) => setModelForm((f) => ({ ...f, isDefault: e.target.checked }))}>
                设为默认锚
              </Checkbox>
            </div>
            <div className="space-y-1.5">
              <p className="text-sm leading-normal text-[var(--muted)]">用途标签（受控四值，词表外后端 1001）</p>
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
            </div>
            <div className="flex justify-end gap-2 pt-1">
              <Button
                onClick={() => {
                  setModelForm(emptyModelForm);
                  setModelTab('list');
                }}
              >
                返回清单
              </Button>
              <Button type="primary" loading={submitting} onClick={() => void saveModel()}>
                {modelForm.id ? '保存模型' : '创建模型'}
              </Button>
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
