// 角色管理（FE1b 草稿·Commit 2）：DataTable + 权限码展示 + PermCheckTree（分组树
// 三态联动）+ 内置角色只读 Tag + 删除 ConfirmDialog + toast。
// Commit 1 联动：listRoles/createRole/updateRole/deleteRole 全部带 tenantId；
// createRole body 扁平 perms{name 必填}（旧 menuPerms/resourcePerms 会被后端忽略）。
// 门控：menu:roles；写操作 role:manage（scope tenant）。4702 内置拒改/删、4703 被引用拒删。
// 放行后替换 RolesPage.tsx。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { PermItemDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { PermCheckTree } from '@/components/PermCheckTree';

export function RolesPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { refresh } = useMe();
  const [roles, setRoles] = useState<RoleDto[] | null>(null);
  const [tree, setTree] = useState<PermItemDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [code, setCode] = useState('');
  const [name, setName] = useState('');
  const [scope, setScope] = useState<1 | 2>(1);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<RoleDto | null>(null);
  const [editName, setEditName] = useState('');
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

  const columns: Column<RoleDto>[] = [
    {
      key: 'name',
      header: '角色',
      className: 'min-w-[180px]',
      render: (r) => (
        <span className="cell-title">
          {r.name || r.code}
          <span className="ml-2 font-mono text-[11px] font-normal text-[var(--muted)]">{r.code}</span>
          {r.builtin ? <span className="ml-2 align-middle"><Tag tone="neutral">内置</Tag></span> : null}
        </span>
      ),
    },
    {
      key: 'scope',
      header: '级别',
      className: 'w-24 text-center',
      render: (r) => (r.scope === 1 ? <Tag tone="accent">租户级</Tag> : <Tag tone="accent">团队级</Tag>),
    },
    {
      key: 'perms',
      header: '权限码',
      className: 'min-w-[220px]',
      titleOf: (r) => permsOf(r).join('、') || undefined,
      render: (r) => {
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
      key: 'actions',
      header: '操作',
      className: 'w-28 text-center',
      render: (r) => (
        <RequirePerm code="role:manage" scope="tenant">
          {r.builtin ? (
            <span className="inline-flex items-center gap-1">
              {/* cortex 语义：内置只读但可复制——从基线派生新自定义角色 */}
              <IconBtn
                icon="archive"
                label="复制为新角色"
                onClick={() => {
                  setCreating(true);
                  setCode('');
                  setName(`${r.name}（副本）`);
                  setScope(r.scope === 1 ? 1 : 2);
                  setChecked(new Set(permsOf(r)));
                  setDialogError(null);
                }}
              />
              <span className="text-xs text-[var(--muted)]">只读</span>
            </span>
          ) : (
            <span className="inline-flex justify-center gap-1">
              <IconBtn
                icon="pencil"
                label="编辑"
                onClick={() => {
                  setEditing(r);
                  setEditName(r.name);
                  setEditChecked(new Set(permsOf(r)));
                  setDialogError(null);
                }}
              />
              <IconBtn
                icon="archive"
                label="复制为新角色"
                onClick={() => {
                  // cortex 模式复制：代码留空（必填校验拦）、名称加（副本）、
                  // 级别与权限集全量继承——从基线派生新自定义角色
                  setCreating(true);
                  setCode('');
                  setName(`${r.name || r.code}（副本）`);
                  setScope(r.scope === 1 ? 1 : 2);
                  setChecked(new Set(permsOf(r)));
                  setDialogError(null);
                }}
              />
              <IconBtn icon="trash" label="删除" tone="danger" onClick={() => setRemoving(r)} />
            </span>
          )}
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async () => {
    const trimmed = code.trim();
    if (!tenantId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createRole(tenantId, {
        code: trimmed,
        name: name.trim() || trimmed,
        scope,
        perms: [...checked],
      });
      setCreating(false);
      setCode('');
      setName('');
      setChecked(new Set());
      toast.success('角色已创建');
      void refresh();
      load();
    } catch (e: unknown) {
      // role_may_hold 1001 等服务端消息直接透出
      setDialogError(e instanceof Error ? e.message : '创建角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async () => {
    if (!tenantId || !editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateRole(tenantId, editing.id, {
        name: editName.trim() || undefined,
        perms: [...editChecked],
      });
      setEditing(null);
      toast.success('角色权限集已保存');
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
      toast.success(`角色「${removing.name || removing.code}」已删除`);
      setRemoving(null);
      void refresh();
      load();
    } catch (e: unknown) {
      // 4702 内置 / 4703 被成员引用——服务端消息直接透出
      toast.error(e instanceof Error ? e.message : '删除角色失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const permTreeField = (scopeLevel: 1 | 2, current: Set<string>, apply: (next: Set<string>) => void) => (
    <Field label="权限集" hint={scopeLevel === 1 ? '租户级角色可勾选租户与团队权限；团队级角色仅团队权限。' : '团队级角色仅可勾选团队作用域权限码。'}>
      <PermCheckTree items={tree} scopes={scopesFor(scopeLevel)} selected={current} onChange={apply} />
    </Field>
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
        <ErrorBanner message={loadError} />
        <Toolbar
          left={
            <>
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索角色或权限码…" />
              <Tag tone="accent">共 {roles?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="role:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建角色
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={roles === null ? null : pager.pageRows}
          rowKey={(r) => r.id}
          empty={
            <EmptyState
              icon="shield"
              title={keyword ? '没有匹配的角色' : '暂无自定义角色'}
              hint={keyword ? '换个关键词试试' : '内置角色（租户管理员/团队成员等）默认就绪；点击右上角「新建角色」创建自定义角色'}
              action={
                !keyword ? (
                  <RequirePerm code="role:manage" scope="tenant">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建角色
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
        title="新建角色"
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
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <div className="grid grid-cols-2 gap-4">
            <Field label="角色代码" htmlFor="role-code" hint="标识符，如 reviewer。">
              <input id="role-code" className="form-control" value={code} onChange={(e) => setCode(e.target.value)} />
            </Field>
            <Field label="显示名" htmlFor="role-name">
              <input id="role-name" className="form-control" value={name} onChange={(e) => setName(e.target.value)} placeholder="缺省与代码一致" />
            </Field>
          </div>
          <Field label="级别" htmlFor="role-scope" hint="团队级角色只能勾选团队作用域的权限码。">
            <select
              id="role-scope"
              className="form-control"
              value={scope}
              onChange={(e) => {
                const next = Number(e.target.value) === 2 ? 2 : 1;
                setScope(next === 2 ? 2 : 1);
                if (next === 2) {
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
            >
              <option value={1}>租户级</option>
              <option value={2}>团队级</option>
            </select>
          </Field>
          {permTreeField(scope, checked, setChecked)}
        </div>
      </Modal>

      <Modal
        open={editing != null}
        title="编辑角色"
        onClose={() => setEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitEdit()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <p className="text-sm text-[var(--muted)]">
            调整「{editing?.name || editing?.code}」（{editing?.scope === 1 ? '租户级' : '团队级'}）；保存后该角色全部成员的权限簿立即失效并重拉。
          </p>
          <Field label="显示名" htmlFor="role-edit-name">
            <input id="role-edit-name" className="form-control" value={editName} onChange={(e) => setEditName(e.target.value)} />
          </Field>
          {editing ? permTreeField(editing.scope === 1 ? 1 : 2, editChecked, setEditChecked) : null}
        </div>
      </Modal>

      <ConfirmDialog
        open={removing != null}
        title="删除角色"
        message={`删除「${removing?.name || removing?.code}」？仍有成员引用时会被拒绝（4703），内置角色不可删除（4702）。`}
        confirmText="确认删除"
        danger
        submitting={submitting}
        onConfirm={() => void submitRemove()}
        onClose={() => setRemoving(null)}
      />
    </div>
  );
}
