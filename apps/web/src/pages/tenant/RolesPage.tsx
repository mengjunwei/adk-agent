// 角色管理（FE1b→批5-1 antd 换装）：Table + 权限码展示 + PermCheckTree（自研保留，
// 分组树三态联动）+ 内置角色只读 Tag + 删除 antd Modal 危险确认 + message。
// Commit 1 联动：listRoles/createRole/updateRole/deleteRole 全部带 tenantId；
// createRole body 扁平 perms{name 必填}（旧 menuPerms/resourcePerms 会被后端忽略）。
// 门控：menu:roles；写操作 role:manage（scope tenant）。4702 内置拒改/删、4703 被引用拒删。
// 批5-1 表单内原生 select 保留（批5-2 随 Form 迁移换 antd Select）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Form, Input, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { PermItemDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { PermCheckTree } from '@/components/PermCheckTree';

export function RolesPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { me, refresh } = useMe();
  // 团队锚列三档显隐（me 投影双旗标口径）——RoleDto.teamId null = 租户全域
  // （存量语义：任意团队可挂），非空 = 锚定该团队（E 件归属标注③）
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const teamNameOf = (id: string | null) => (id ? me?.teams.find((t) => t.id === id)?.name ?? '—' : '—');
  const tenantNameOf = (id: string | null) =>
    id ? me?.teams.find((t) => t.id === id)?.tenantName ?? '—' : '—';
  const [roles, setRoles] = useState<RoleDto[] | null>(null);
  const [tree, setTree] = useState<PermItemDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{ code: string; name?: string; scope: 1 | 2 }>();
  // scope 由 Form 持有（useWatch 读取）；切团队级清租户码副作用留在 Select onChange
  const scope: 1 | 2 = Form.useWatch('scope', createForm) ?? 1;
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<RoleDto | null>(null);
  const [editForm] = Form.useForm<{ editName?: string }>();
  const [editChecked, setEditChecked] = useState<Set<string>>(new Set());
  const [removing, setRemoving] = useState<RoleDto | null>(null);

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listRoles(tenantId)
      .then((rows) => {
        setLoadError(null);
        setRoles(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '角色列表加载失败');
        setRoles([]);
      });
    void client
      .getPermTree()
      .then(setTree)
      .catch(() => setTree([]));
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  // role_may_hold 前端同语义：租户级角色可勾租户+团队码，团队级仅团队码（服务端仍校验）
  const scopesFor = (scopeLevel: 1 | 2): ('tenant' | 'team')[] =>
    scopeLevel === 1 ? ['tenant', 'team'] : ['team'];

  const permsOf = (r: RoleDto): string[] => [...r.menuPerms, ...r.resourcePerms];

  const filtered = useMemo(() => {
    const rows = roles ?? [];
    const k = keyword.trim().toLowerCase();
    const matched = k
      ? rows.filter(
          (r) =>
            r.code.toLowerCase().includes(k) ||
            r.name.toLowerCase().includes(k) ||
            permsOf(r).some((c) => c.toLowerCase().includes(k)),
        )
      : rows;
    // 内置角色置顶（cortex 模式 4：管理视图先示不可变基线，再列可编辑项）
    return [...matched].sort((a, b) => Number(b.builtin) - Number(a.builtin));
  }, [roles, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<RoleDto> = [
    {
      title: '角色',
      key: 'name',
      ellipsis: true,
      render: (_, r) => (
        <span className="cell-title">
          {r.name || r.code}
          <span className="ml-2 font-mono text-[11px] font-normal text-[var(--muted)]">{r.code}</span>
          {r.builtin ? <span className="ml-2 align-middle"><Tag>内置</Tag></span> : null}
        </span>
      ),
    },
    {
      title: '级别',
      dataIndex: 'scope',
      width: 96,
      align: 'center',
      render: (_, r) => <Tag color="processing">{r.scope === 1 ? '租户级' : '团队级'}</Tag>,
    },
    // 团队锚列（E 件归属标注③）——三档数据驱动；null = 租户全域
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 130,
            ellipsis: true,
            render: (_, r) =>
              r.teamId == null ? (
                <Tag>全域</Tag>
              ) : (
                <span className="text-xs">{teamNameOf(r.teamId)}</span>
              ),
          } as ColumnsType<RoleDto>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 130,
            ellipsis: true,
            render: (_, r) => <span className="text-xs">{tenantNameOf(r.teamId)}</span>,
          } as ColumnsType<RoleDto>[number],
        ]
      : []),
    {
      title: '权限码',
      key: 'perms',
      ellipsis: { showTitle: true },
      render: (_, r) => {
        const perms = permsOf(r);
        return perms.length > 0 ? (
          <span className="text-xs text-[var(--muted)]">
            {perms.slice(0, 6).map((c) => (
              <span key={c} className="mr-1 rounded border border-[var(--border)] px-1 py-px font-mono">
                {c}
              </span>
            ))}
            {perms.length > 6 ? <span className="ml-1">+{perms.length - 6}</span> : null}
          </span>
        ) : (
          <span className="text-xs text-[var(--muted)]">—</span>
        );
      },
    },
    {
      title: '操作',
      key: 'actions',
      width: 128,
      align: 'center',
      render: (_, r) => (
        <RequirePerm code="role:manage" scope="tenant">
          {r.builtin ? (
            <span className="inline-flex items-center gap-1">
              {/* cortex 语义：内置只读但可复制——从基线派生新自定义角色 */}
              <Button
                type="text"
                size="small"
                title="复制为新角色"
                aria-label="复制为新角色"
                icon={<Icon name="archive" size={15} />}
                onClick={() => {
                  setCreating(true);
                  createForm.setFieldsValue({ code: '', name: `${r.name}（副本）`, scope: r.scope === 1 ? 1 : 2 });
                  setChecked(new Set(permsOf(r)));
                  setDialogError(null);
                }}
              />
              <span className="text-xs text-[var(--muted)]">只读</span>
            </span>
          ) : (
            <span className="inline-flex justify-center gap-1">
              <Button
                type="text"
                size="small"
                title="编辑"
                aria-label="编辑"
                icon={<Icon name="pencil" size={15} />}
                onClick={() => {
                  setEditing(r);
                  setEditChecked(new Set(permsOf(r)));
                  setDialogError(null);
                }}
              />
              <Button
                type="text"
                size="small"
                title="复制为新角色"
                aria-label="复制为新角色"
                icon={<Icon name="archive" size={15} />}
                onClick={() => {
                  // cortex 模式复制：代码留空（必填校验拦）、名称加（副本）、
                  // 级别与权限集全量继承——从基线派生新自定义角色
                  setCreating(true);
                  createForm.setFieldsValue({ code: '', name: `${r.name || r.code}（副本）`, scope: r.scope === 1 ? 1 : 2 });
                  setChecked(new Set(permsOf(r)));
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
                onClick={() => setRemoving(r)}
              />
            </span>
          )}
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async (values: { code: string; name?: string }) => {
    const trimmed = values.code.trim();
    if (!tenantId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createRole(tenantId, {
        code: trimmed,
        name: (values.name ?? '').trim() || trimmed,
        scope,
        perms: [...checked],
      });
      setCreating(false);
      createForm.resetFields();
      setChecked(new Set());
      msg.success('角色已创建');
      void refresh();
      load();
    } catch (e: unknown) {
      // role_may_hold 1001 等服务端消息直接透出
      setDialogError(e instanceof Error ? e.message : '创建角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async (values: { editName?: string }) => {
    if (!tenantId || !editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateRole(tenantId, editing.id, {
        name: (values.editName ?? '').trim() || undefined,
        perms: [...editChecked],
      });
      setEditing(null);
      msg.success('角色权限集已保存');
      void refresh();
      load();
    } catch (e: unknown) {
      // 内置角色 4702——服务端消息直接透出
      setDialogError(e instanceof Error ? e.message : '保存角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!tenantId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteRole(tenantId, removing.id);
      msg.success(`角色「${removing.name || removing.code}」已删除`);
      setRemoving(null);
      void refresh();
      load();
    } catch (e: unknown) {
      // 4702 内置 / 4703 被成员引用——服务端消息直接透出
      msg.error(e instanceof Error ? e.message : '删除角色失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const permTreeField = (scopeLevel: 1 | 2, current: Set<string>, apply: (next: Set<string>) => void) => (
    <Form.Item label="权限集" extra={scopeLevel === 1 ? '租户级角色可勾选租户与团队权限；团队级角色仅团队权限。' : '团队级角色仅可勾选团队作用域权限码。'}>
      <PermCheckTree items={tree} scopes={scopesFor(scopeLevel)} selected={current} onChange={apply} />
    </Form.Item>
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>角色管理</h2>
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
                placeholder="搜索角色或权限码…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {roles?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="role:manage" scope="tenant">
              <Button type="primary" onClick={() => setCreating(true)}>
                新建角色
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={roles === null ? undefined : pager.pageRows}
            rowKey="id"
            loading={roles === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="shield"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的角色' : '暂无自定义角色'}
                  hint={keyword ? '换个关键词或调整筛选条件试试' : '内置角色（租户管理员/团队成员等）默认就绪；点击右上角「新建角色」创建自定义角色'}
                  action={
                    !keyword ? (
                      <RequirePerm code="role:manage" scope="tenant">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建角色
                        </Button>
                      </RequirePerm>
                    ) : undefined
                  }
                />
              ),
            }}
          />
        </div>
        <Pager pager={pager} />
      </main>

      <Modal
        open={creating}
        destroyOnHidden
        title="新建角色"
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => createForm.submit()}>
            创建
          </Button>
        }
      >
        <Form
            form={createForm}
            layout="vertical"
            onFinish={submitCreate}
            onFinishFailed={() => {
              // W-NEW-09/14 收口：校验拒绝（如 code pattern）原为「静默失败」观感——
              // 权限树长弹窗里字段红字视觉不显眼，补 toast 提醒（与供应商页反馈模式对齐）
              msg.warning('表单校验未通过，请检查标红字段');
            }}
          >
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <div className="grid grid-cols-2 gap-4">
            <Form.Item label="角色代码" name="code" rules={[{ required: true, whitespace: true, message: '角色代码必填' }, { pattern: /^[a-z0-9_]{1,64}$/, message: '角色 code 只能由小写字母、数字、下划线组成（1-64 位）' }]} extra="标识符（小写字母/数字/下划线，1-64 位），如 reviewer。">
              <Input />
            </Form.Item>
            <Form.Item label="显示名" name="name">
              <Input placeholder="缺省与代码一致" />
            </Form.Item>
          </div>
          <Form.Item label="级别" name="scope" initialValue={1} extra="团队级角色只能勾选团队作用域的权限码。">
            <Select
              className="w-full"
              virtual={false}
              onChange={(v) => {
                if (v === 2) {
                  // 切到团队级：清掉已勾的租户码
                  setChecked((prev) => {
                    const out = new Set<string>();
                    for (const c of prev) {
                      const item = tree.find((p) => p.code === c);
                      if (item?.scope === 'team') out.add(c);
                    }
                    return out;
                  });
                }
              }}
              options={[
                { value: 1, label: '租户级' },
                { value: 2, label: '团队级' },
              ]}
            />
          </Form.Item>
          {permTreeField(scope, checked, setChecked)}
        </Form>
      </Modal>

      <Modal
        open={editing != null}
        destroyOnHidden
        title="编辑角色"
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => editForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={editForm} layout="vertical" onFinish={submitEdit}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <p className="text-sm text-[var(--muted)]">
            调整「{editing?.name || editing?.code}」（{editing?.scope === 1 ? '租户级' : '团队级'}）；保存后该角色全部成员的权限簿立即失效并重拉。
          </p>
          <Form.Item label="显示名" name="editName" initialValue={editing?.name}>
            <Input />
          </Form.Item>
          {editing ? permTreeField(editing.scope === 1 ? 1 : 2, editChecked, setEditChecked) : null}
        </Form>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        destroyOnHidden
        title="删除角色"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除「${removing?.name || removing?.code}」？仍有成员引用时会被拒绝（4703），内置角色不可删除（4702）。`}
        </p>
      </Modal>
    </div>
  );
}
