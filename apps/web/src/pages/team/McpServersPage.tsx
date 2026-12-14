// MCP 管理（FE2 →批5-1 antd 换装）：列表/新建/编辑/启停/删除/连通性探测。
// 隔离口径同 SkillsPage（owner 硬性要求）：强绑定当前团队、查询永不脱 teamId、
// 同名 slug 跨团队天然隔离（(team_id, slug) 唯一）、无团队上下文不发请求。
// 门控：mcp:read / 写 mcp:manage。env/headers 明文编辑、列表展示服务端掩码（envMask/headersMask）。
// 批5-1 表单内原生 select/textarea 保留（批5-2 随 Form 迁移换 antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Empty, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { McpServerDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { Field } from '@/components/ui';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { Icon } from '@/components/feIcons';

const TRANSPORT_LABEL: Record<number, string> = { 1: 'stdio', 2: 'sse', 3: 'http' };

interface McpForm {
  slug: string;
  transport: number;
  command: string;
  args: string;
  env: string;
  baseUrl: string;
  headers: string;
  enabled: boolean;
}

const EMPTY_FORM: McpForm = { slug: '', transport: 1, command: '', args: '', env: '', baseUrl: '', headers: '', enabled: true };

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

function formBody(f: McpForm) {
  return {
    slug: f.slug.trim(),
    transport: f.transport,
    command: f.command.trim() || null,
    args: parseLines(f.args),
    env: parsePairs(f.env),
    baseUrl: f.baseUrl.trim() || null,
    headers: parsePairs(f.headers),
    enabled: f.enabled,
  };
}

export function McpServersPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // 隔离锚 = 当前团队上下文（切换器状态），路由字符串不作锚——teamId 永来自 me/切换器
  const teamId = me?.teams.find((t) => t.id === currentTeam?.id)?.id ?? currentTeam?.id ?? null;

  const [servers, setServers] = useState<McpServerDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<McpServerDto | null>(null);
  const [form, setForm] = useState<McpForm>(EMPTY_FORM);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [removing, setRemoving] = useState<McpServerDto | null>(null);
  const [probing, setProbing] = useState<string | null>(null);

  const load = useCallback(() => {
    if (!teamId) return;
    void client
      .listMcpServers(teamId)
      .then((rows) => {
        setLoadError(null);
        setServers(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : 'MCP 清单加载失败');
        setServers([]);
      });
  }, [client, teamId]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = servers ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (s) =>
        s.slug.toLowerCase().includes(k) ||
        (s.command ?? '').toLowerCase().includes(k) ||
        (s.baseUrl ?? '').toLowerCase().includes(k),
    );
  }, [servers, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<McpServerDto> = [
    {
      title: 'MCP Server',
      dataIndex: 'slug',
      ellipsis: true,
      render: (_, s) => <span className="cell-title">{s.slug}</span>,
    },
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
        <RequirePerm code="mcp:manage" scope="team">
          <span className="inline-flex justify-center gap-1">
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
                setForm({
                  slug: s.slug,
                  transport: s.transport,
                  command: s.command ?? '',
                  args: s.args.join('\n'),
                  env: '',
                  baseUrl: s.baseUrl ?? '',
                  headers: '',
                  enabled: s.enabled,
                });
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
          </span>
        </RequirePerm>
      ),
    },
  ];

  const probe = async (s: McpServerDto) => {
    if (!teamId || probing) return;
    setProbing(s.id);
    try {
      const r = await client.probeMcpServer(teamId, s.id);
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
    if (!teamId || submitting) return;
    setSubmitting(true);
    try {
      await client.updateMcpServer(teamId, s.id, { enabled: !s.enabled });
      msg.success(`MCP「${s.slug}」已${s.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitCreate = async () => {
    if (!teamId || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createMcpServer(teamId, formBody(form));
      setCreating(false);
      setForm(EMPTY_FORM);
      msg.success(`MCP「${form.slug.trim()}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建 MCP 失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async () => {
    if (!teamId || !editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      const body = formBody(form);
      // slug 不可改（V1）；env/headers 留空 = 不变更既有掩码值（PATCH 全省略语义）
      await client.updateMcpServer(teamId, editing.id, {
        command: body.command ?? undefined,
        args: body.args,
        baseUrl: body.baseUrl ?? undefined,
        enabled: body.enabled,
        ...(parseLines(form.env).length > 0 ? { env: parsePairs(form.env) } : {}),
        ...(parseLines(form.headers).length > 0 ? { headers: parsePairs(form.headers) } : {}),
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
    if (!teamId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteMcpServer(teamId, removing.id);
      msg.success(`MCP「${removing.slug}」已删除`);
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
      {dialogError ? <Alert type="error" showIcon message={dialogError} /> : null}
      <Field label="slug" htmlFor="mcp-slug" hint="本团队内唯一；跨团队同名互不影响；创建后不可改名。">
        <Input
          id="mcp-slug"
          value={form.slug}
          disabled={editing != null}
          onChange={(e) => setForm((f) => ({ ...f, slug: e.target.value }))}
          placeholder="例如：filesystem"
        />
      </Field>
      <Field label="传输" htmlFor="mcp-transport">
        <select
          id="mcp-transport"
          className="form-control"
          value={form.transport}
          onChange={(e) => setForm((f) => ({ ...f, transport: Number(e.target.value) }))}
        >
          <option value={1}>stdio</option>
          <option value={2}>sse</option>
          <option value={3}>http</option>
        </select>
      </Field>
      {form.transport === 1 ? (
        <Field label="启动命令" htmlFor="mcp-command" hint="例如：npx -y @modelcontextprotocol/server-filesystem /path">
          <Input id="mcp-command" className="font-mono text-xs" value={form.command} onChange={(e) => setForm((f) => ({ ...f, command: e.target.value }))} />
        </Field>
      ) : (
        <Field label="Base URL" htmlFor="mcp-baseurl">
          <Input id="mcp-baseurl" className="font-mono text-xs" value={form.baseUrl} onChange={(e) => setForm((f) => ({ ...f, baseUrl: e.target.value }))} placeholder="http://127.0.0.1:3000/sse" />
        </Field>
      )}
      <Field label="参数（每行一条）" htmlFor="mcp-args">
        <textarea id="mcp-args" className="form-control min-h-16 font-mono text-xs" value={form.args} onChange={(e) => setForm((f) => ({ ...f, args: e.target.value }))} />
      </Field>
      <Field label="环境变量（每行 KEY=value）" htmlFor="mcp-env" hint={editing != null ? '编辑时留空 = 不变更既有值（服务端掩码存储，不可回读）。' : '服务端掩码存储，列表只显示条数。'}>
        <textarea id="mcp-env" className="form-control min-h-16 font-mono text-xs" value={form.env} onChange={(e) => setForm((f) => ({ ...f, env: e.target.value }))} placeholder="API_KEY=sk-…" />
      </Field>
      <Field label="请求头（每行 Key=value）" htmlFor="mcp-headers" hint={editing != null ? '编辑时留空 = 不变更既有值。' : undefined}>
        <textarea id="mcp-headers" className="form-control min-h-16 font-mono text-xs" value={form.headers} onChange={(e) => setForm((f) => ({ ...f, headers: e.target.value }))} />
      </Field>
      <label className="flex items-center gap-2 text-sm text-[var(--text)]">
        <input type="checkbox" checked={form.enabled} onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))} />
        创建即启用
      </label>
    </div>
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>MCP 管理</h2>
          {currentTeam ? <Tag color="processing">{currentTeam.name}</Tag> : null}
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
            <>
              <Input
                allowClear
                prefix={<Icon name="search" size={14} className="text-[var(--muted)]" />}
                value={keyword}
                onChange={(e) => {
                  setKeyword(e.target.value);
                  pager.reset();
                }}
                placeholder="搜索 slug、命令或 URL…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {servers?.length ?? 0} 个</Tag>
            </>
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
            dataSource={teamId ? (servers === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={teamId ? servers === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的 MCP Server' : teamId ? '本团队暂无 MCP Server' : '选择租户与团队后查看'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword
                          ? '换个关键词试试'
                          : teamId
                            ? '点击右上角「新建 MCP」接入本团队的工具服务；同名 slug 本团队内唯一，跨团队互不可见'
                            : '在顶部切换器选择租户与团队后管理本团队的 MCP 服务'}
                      </div>
                    </>
                  }
                >
                  {!keyword && teamId ? (
                    <RequirePerm code="mcp:manage" scope="team">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建 MCP
                      </Button>
                    </RequirePerm>
                  ) : null}
                </Empty>
              ),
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
          <Button type="primary" loading={submitting} onClick={() => void submitCreate()}>
            创建
          </Button>
        }
      >
        {formFields}
      </Modal>

      <Modal
        open={editing != null}
        title={`编辑 MCP — ${editing?.slug ?? ''}`}
        destroyOnHidden
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => void submitEdit()}>
            保存
          </Button>
        }
      >
        {formFields}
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
