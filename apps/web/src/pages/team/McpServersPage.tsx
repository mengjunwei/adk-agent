// MCP 管理（FE2 →批5-1 antd 换装 →GLOBALVIEW 二期聚合）：跨团队聚合列表（GET /api/mcp-servers）/
// 新建（显式选团队+记忆上次）/编辑/启停/删除/连通性探测；写路径 teamId 一律取行内。
// 门控：mcp:read / 写 mcp:manage。env/headers 明文编辑、列表展示服务端掩码（envMask/headersMask）。
// 批5-1 表单内原生 select/textarea 保留（批5-2 随 Form 迁移换 antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { McpServerDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { FilterBar, matchStatus, type StatusFilter } from '@/components/FilterBar';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';

const TRANSPORT_LABEL: Record<number, string> = { 1: 'stdio', 2: 'sse', 3: 'http' };

interface McpForm {
  slug: string;
  displayName: string;
  transport: number;
  command: string;
  args: string;
  env: string;
  baseUrl: string;
  headers: string;
  enabled: boolean;
}

/** args/env/headers 的行文本 ⇄ 结构化转换（每行一条；env/headers 为 key=value）。 */
function parseLines(text: string): string[] {
  return text
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
}

function parsePairs(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of parseLines(text)) {
    const eq = line.indexOf('=');
    if (eq > 0) out[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
  }
  return out;
}

function formBody(f: Partial<McpForm> & Pick<McpForm, 'slug' | 'transport' | 'enabled'>) {
  return {
    slug: f.slug.trim(),
    displayName: (f.displayName ?? '').trim(),
    transport: f.transport,
    command: (f.command ?? '').trim() || null,
    args: parseLines(f.args ?? ''),
    env: parsePairs(f.env ?? ''),
    baseUrl: (f.baseUrl ?? '').trim() || null,
    headers: parsePairs(f.headers ?? ''),
    enabled: f.enabled,
  };
}

export function McpServersPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // GLOBALVIEW 二期：归属列数据驱动显隐 + 行级写码判定（聚合行跨团队）
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const hasTeams = (me?.teams.length ?? 0) > 0;
  const teamNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.name ?? '—';
  const tenantNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.tenantName ?? '—';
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

  const [servers, setServers] = useState<McpServerDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');  // 批5-4 筛选升级：状态 + 页面专属筛选（AND 叠加关键词，前端过滤）
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('');
  const [transportFilter, setTransportFilter] = useState<number | ''>('');

  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<McpServerDto | null>(null);
  const [mcpForm] = Form.useForm<{ slug: string; displayName: string; command?: string; baseUrl?: string; args?: string; env?: string; headers?: string; teamId?: string }>();
  const [transport, setTransport] = useState(1);
  const [enabled, setEnabled] = useState(true);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [removing, setRemoving] = useState<McpServerDto | null>(null);
  const [probing, setProbing] = useState<string | null>(null);

  // GLOBALVIEW 二期：聚合数据面（me 未装载前不发请求）
  const load = useCallback(() => {
    if (!me) return;
    void client
      .listAllMcpServers()
      .then((rows) => {
        setLoadError(null);
        setServers(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : 'MCP 清单加载失败');
        setServers([]);
      });
  }, [client, me]);

  useEffect(() => {
    load();
  }, [load]);

  // 弹窗开时注入初始团队（destroyOnHidden 重挂载后 effect 注入——initialValue 跨重挂载不刷新）
  useEffect(() => {
    if (creating) mcpForm.setFieldValue('teamId', pickInitialTeamId());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [creating, mcpForm]);

  const filtered = useMemo(() => {
    const rows = servers ?? [];
    const k = keyword.trim().toLowerCase();
    // 批5-4：关键词（slug/命令/URL 模糊）+ 状态 + 传输类型 AND 叠加
    return rows.filter(
      (s) =>
        (!k ||
          s.slug.toLowerCase().includes(k) ||
          s.displayName.toLowerCase().includes(k) ||
          (s.command ?? '').toLowerCase().includes(k) ||
          (s.baseUrl ?? '').toLowerCase().includes(k)) &&
        matchStatus(statusFilter, s.enabled) &&
        (transportFilter === '' || s.transport === transportFilter),
    );
  }, [servers, keyword, statusFilter, transportFilter]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<McpServerDto> = [
    {
      title: 'MCP Server',
      dataIndex: 'slug',
      ellipsis: true,
      // 中文名称批：主列 displayName 优先（存量回填=slug），slug 小字辅助
      render: (_, s) => (
        <span className="cell-title">
          {s.displayName || s.slug}
          <span className="ml-1.5 text-[11px] text-[var(--muted)] font-mono">{s.slug}</span>
        </span>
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
            render: (_: unknown, s: McpServerDto) => <span className="cell-muted">{teamNameOf(s.teamId)}</span>,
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
            render: (_: unknown, s: McpServerDto) => <span className="cell-muted">{tenantNameOf(s.teamId)}</span>,
          },
        ]
      : []),
    {
      title: '传输',
      dataIndex: 'transport',
      width: 96,
      align: 'center',
      render: (_, s) => <Tag color="processing">{TRANSPORT_LABEL[s.transport] ?? String(s.transport)}</Tag>,
    },
    {
      title: '端点',
      key: 'endpoint',
      ellipsis: { showTitle: true },
      render: (_, s) => (
        <span className="cell-muted truncate">
          {s.transport === 1 ? (s.command ?? '—') : (s.baseUrl ?? '—')}
        </span>
      ),
    },
    {
      title: '环境/头',
      key: 'secrets',
      width: 112,
      align: 'center',
      render: (_, s) =>
        s.envMask.length + s.headersMask.length > 0 ? (
          <span className="text-xs text-[var(--muted)]">
            env {s.envMask.length} / headers {s.headersMask.length}
          </span>
        ) : (
          <span className="text-xs text-[var(--muted)]">—</span>
        ),
    },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 96,
      align: 'center',
      render: (_, s) => (s.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>),
    },
    {
      title: '操作',
      key: 'actions',
      width: 160,
      align: 'center',
      render: (_, s) => (
        // GLOBALVIEW 聚合面：写钮显隐按行内团队码（服务端实闸兜底）
        <span className="inline-flex justify-center gap-1">
          {rowHasPerm(s.teamId, 'mcp:manage') ? (
            <>
            <Button
              type="text"
              size="small"
              title="探测连通性"
              aria-label="探测连通性"
              disabled={probing === s.id}
              icon={<Icon name="search" size={15} />}
              onClick={() => void probe(s)}
            />
            <Button
              type="text"
              size="small"
              danger={s.enabled}
              title={s.enabled ? '停用' : '启用'}
              aria-label={s.enabled ? '停用' : '启用'}
              icon={<Icon name="power" size={15} />}
              onClick={() => void toggleEnabled(s)}
            />
            <Button
              type="text"
              size="small"
              title="编辑"
              aria-label="编辑"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setEditing(s);
                mcpForm.setFieldsValue({
                  slug: s.slug,
                  displayName: s.displayName,
                  command: s.command ?? '',
                  args: s.args.join('\n'),
                  baseUrl: s.baseUrl ?? '',
                });
                setTransport(s.transport);
                setEnabled(s.enabled);
                setDialogError(null);
              }}
            />
            <Button
              type="text"
              size="small"
              danger
              title="删除"
              aria-label="删除"
              icon={<Icon name="trash" size={15} />}
              onClick={() => setRemoving(s)}
            />
            </>
          ) : null}
        </span>
      ),
    },
  ];

  const probe = async (s: McpServerDto) => {
    if (probing) return;
    setProbing(s.id);
    try {
      const r = await client.probeMcpServer(s.teamId, s.id);
      // ProbeResult 字段面按生成物：ok/latencyMs/message 语义由信封透出
      const detail = 'detail' in r && r.detail ? String(r.detail) : '';
      msg.success(`「${s.slug}」探测完成${detail ? `：${detail}` : ''}`);
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '探测失败');
    } finally {
      setProbing(null);
    }
  };

  const toggleEnabled = async (s: McpServerDto) => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await client.updateMcpServer(s.teamId, s.id, { enabled: !s.enabled });
      msg.success(`MCP「${s.slug}」已${s.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitCreate = async (values: { slug: string; displayName: string; command?: string; baseUrl?: string; args?: string; env?: string; headers?: string; teamId?: string }) => {
    const tid = values.teamId ?? me?.teams[0]?.id ?? null;
    if (!tid || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      // 未触碰字段以 undefined 进 onFinish values——formBody 已空安全（?? ''），无需默认覆盖
      await client.createMcpServer(tid, formBody({ ...values, transport, enabled }));
      // GLOBALVIEW：记忆上次创建团队（跨资源类共享键）
      try {
        localStorage.setItem('adk.lastResourceTeamId', tid);
      } catch {
        // 存储不可用忽略
      }
      setCreating(false);
      mcpForm.resetFields();
      msg.success(`MCP「${values.slug.trim()}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建 MCP 失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async (values: { slug: string; displayName: string; command?: string; baseUrl?: string; args?: string; env?: string; headers?: string; teamId?: string }) => {
    if (!editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      const body = formBody({ ...values, transport, enabled });
      // slug 不可改（V1）；env/headers 留空 = 不变更既有掩码值（PATCH 全省略语义）
      await client.updateMcpServer(editing.teamId, editing.id, {
        displayName: body.displayName,
        command: body.command ?? undefined,
        args: body.args,
        baseUrl: body.baseUrl ?? undefined,
        enabled: body.enabled,
        ...(parseLines(values.env ?? '').length > 0 ? { env: parsePairs(values.env ?? '') } : {}),
        ...(parseLines(values.headers ?? '').length > 0 ? { headers: parsePairs(values.headers ?? '') } : {}),
      });
      setEditing(null);
      msg.success('MCP 已更新');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '更新 MCP 失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteMcpServer(removing.teamId, removing.id);
      msg.success(`MCP「${removing.displayName || removing.slug}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除 MCP 失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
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
          extra={multiTenant ? 'MCP 归属团队；跨租户时按「租户 / 团队」展示，默认记忆上次选择' : 'MCP 归属团队；默认记忆上次选择'}
        >
          <Select
            placeholder="选择 MCP 归属团队"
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
      <Form.Item
        label="显示名"
        name="displayName"
        rules={[
          { required: true, whitespace: true, message: '显示名必填' },
          { max: 20, message: '显示名建议 20 字以内' },
        ]}
        extra="列表主列展示，建议中文；slug 仍作标识符。"
      >
        <Input placeholder="例如：文件系统服务" />
      </Form.Item>
      <Form.Item label="slug" name="slug" rules={[{ required: true, whitespace: true, message: 'slug 必填' }]} extra="所选团队内唯一；跨团队同名互不影响；创建后不可改名。">
        <Input disabled={editing != null} placeholder="例如：filesystem" />
      </Form.Item>
      <Form.Item label="传输">
        <Select
          className="w-full"
          virtual={false}
          value={transport}
          onChange={(v) => setTransport(v)}
          options={[
            { value: 1, label: 'stdio' },
            { value: 2, label: 'sse' },
            { value: 3, label: 'http' },
          ]}
        />
      </Form.Item>
      {transport === 1 ? (
        <Form.Item label="启动命令" name="command" extra="例如：npx -y @modelcontextprotocol/server-filesystem /path">
          <Input className="font-mono text-xs" />
        </Form.Item>
      ) : (
        <Form.Item label="Base URL" name="baseUrl">
          <Input className="font-mono text-xs" placeholder="http://127.0.0.1:3000/sse" />
        </Form.Item>
      )}
      <Form.Item label="参数（每行一条）" name="args">
        <Input.TextArea className="!min-h-16 font-mono text-xs" rows={3} />
      </Form.Item>
      <Form.Item label="环境变量（每行 KEY=value）" name="env" extra={editing != null ? '编辑时留空 = 不变更既有值（服务端掩码存储，不可回读）。' : '服务端掩码存储，列表只显示条数。'}>
        <Input.TextArea className="!min-h-16 font-mono text-xs" rows={3} placeholder="API_KEY=sk-…" />
      </Form.Item>
      <Form.Item label="请求头（每行 Key=value）" name="headers" extra={editing != null ? '编辑时留空 = 不变更既有值。' : undefined}>
        <Input.TextArea className="!min-h-16 font-mono text-xs" rows={3} />
      </Form.Item>
      <Checkbox checked={enabled} onChange={(e) => setEnabled(e.target.checked)}>
        创建即启用
      </Checkbox>
    </div>
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>MCP 管理</h2>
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
              keywordPlaceholder="搜索显示名、slug、命令或 URL…"
              onKeywordChange={(v) => {
                setKeyword(v);
                pager.reset();
              }}
              status={statusFilter}
              onStatusChange={setStatusFilter}
              extra={
                <Select
                  aria-label="按传输类型筛选"
                  className="w-28"
                  virtual={false}
                  value={transportFilter}
                  onChange={(v) => {
                    setTransportFilter(typeof v === 'number' ? v : '');
                    pager.reset();
                  }}
                  options={[
                    { value: '', label: '全部传输' },
                    { value: 1, label: 'stdio' },
                    { value: 2, label: 'sse' },
                    { value: 3, label: 'http' },
                  ]}
                />
              }
              resultCount={filtered.length}
            />
          }
          right={
            <RequirePerm code="mcp:manage" scope="team">
              <Button type="primary" onClick={() => setCreating(true)}>
                新建 MCP
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={hasTeams ? (servers === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={hasTeams ? servers === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="layers"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的 MCP Server' : hasTeams ? '暂无 MCP Server' : '选择租户与团队后查看'}
                  hint={
                    keyword
                      ? '换个关键词或调整筛选条件试试'
                      : hasTeams
                        ? '聚合展示你有权限的团队 MCP 服务；点击「新建 MCP」接入（slug 所选团队内唯一）'
                        : '在顶部切换器选择租户与团队后管理 MCP 服务'
                  }
                  action={
                    !keyword && hasTeams ? (
                      <RequirePerm code="mcp:manage" scope="team">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建 MCP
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
        title="新建 MCP Server"
        destroyOnHidden
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => mcpForm.submit()}>
            创建
          </Button>
        }
      >
        <Form form={mcpForm} layout="vertical" onFinish={submitCreate}>{formFields}</Form>
      </Modal>

      <Modal
        open={editing != null}
        title={`编辑 MCP — ${editing?.slug ?? ''}`}
        destroyOnHidden
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => mcpForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={mcpForm} layout="vertical" onFinish={submitEdit}>{formFields}</Form>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        title="删除 MCP Server"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除「${removing?.slug}」？本团队的接入配置将被清理，不可恢复。`}
        </p>
      </Modal>

      {/* probing 状态展示（探测中行内反馈）：ICON 为 search 复用，语义=探测 */}
      {probing ? (
        <div className="pointer-events-none fixed bottom-6 right-6 flex items-center gap-2 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-4 py-2 text-sm text-[var(--muted)] shadow-[var(--shadow)]">
          <Icon name="search" size={14} /> 探测中…
        </div>
      ) : null}
    </div>
  );
}
