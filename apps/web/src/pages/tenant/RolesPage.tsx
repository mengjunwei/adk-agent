// 角色管理（A1 Task 5.2 / spec §7）：租户域——列表 + 创建（权限码勾选）+ 编辑 + 删除。
// 门控：路由由 menu:roles 收口；页内写操作按 role:manage（scope tenant）。
// 内置角色只读（拒改拒删 4702）；被成员引用拒删（4703）；role_may_hold 校验失败
// 1001——服务端消息面向用户直接透出。
// 契约出入（对齐 main 现状 routes/admin.rs）：POST /api/roles 仅消费 {code}
// （name/scope/perms 形状随 PATCH 端点上线启用，serde 忽略多余字段，前端按计划
// 契约发全量）；PATCH /api/roles/{id} 尚未进 main（"随路由重组上线"）——编辑保存
// 真机会 404，错误条可读呈现。TODO：PATCH 上线后同轮对接，本页无需改前端。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { PermItemDto, RoleDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

/** 权限树展示分组：菜单码 / 资源码 × 租户 / 团队作用域（平台码不可分配给角色）。 */
function permGroups(tree: PermItemDto[]) {
  const assignable = tree.filter((p) => p.scope === 'tenant' || p.scope === 'team');
  return {
    menu: assignable.filter((p) => p.kind === 1),
    resource: assignable.filter((p) => p.kind === 2),
  };
}

export function RolesPage() {
  const client = useApi();
  const { refresh } = useMe();
  const [roles, setRoles] = useState<RoleDto[] | null>(null);
  const [tree, setTree] = useState<PermItemDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [code, setCode] = useState('');
  const [name, setName] = useState('');
  const [scope, setScope] = useState<1 | 2>(1);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<RoleDto | null>(null);
  const [editChecked, setEditChecked] = useState<Set<string>>(new Set());
  const [removing, setRemoving] = useState<RoleDto | null>(null);
  // 内置角色置顶（cortex 模式 4 / v2 落地要求 2）：渲染前 sort，同 builtin 保持服务端原序（稳定排序）
  const sortedRoles = useMemo(
    () => [...(roles ?? [])].sort((a, b) => Number(b.builtin) - Number(a.builtin)),
    [roles],
  );
  const { paged, page, pageSize, onPageChange } = useClientPaging(sortedRoles);

  const load = useCallback(() => {
    void client
      .listRoles()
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
      .then((rows) => setTree(rows))
      .catch(() => setTree([]));
  }, [client]);

  useEffect(() => {
    load();
  }, [load]);

  const groups = useMemo(() => permGroups(tree), [tree]);
  // role_may_hold 前端同语义过滤：团队级角色只能持团队码（服务端仍会校验）；
  // 创建弹窗级别取 scope state，编辑弹窗取所编辑角色的级别
  const assignableBy = useCallback(
    (scopeLevel: 1 | 2) => (p: PermItemDto) => scopeLevel === 1 || p.scope === 'team',
    [],
  );

  const toggleChecked = (set: Set<string>, code0: string, apply: (next: Set<string>) => void) => {
    const next = new Set(set);
    if (next.has(code0)) next.delete(code0);
    else next.add(code0);
    apply(next);
  };

  const splitChecked = (set: Set<string>): { menuPerms: string[]; resourcePerms: string[] } => {
    const menuPerms = [...set].filter((c) => c.startsWith('menu:'));
    const resourcePerms = [...set].filter((c) => !c.startsWith('menu:'));
    return { menuPerms, resourcePerms };
  };

  const submitCreate = async () => {
    const trimmed = code.trim();
    if (trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createRole({ code: trimmed, name: name.trim() || trimmed, scope, ...splitChecked(checked) });
      setCreating(false);
      setCode('');
      setName('');
      setChecked(new Set());
      toast.success('角色已创建');
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '创建角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async () => {
    if (!editing || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.updateRole(editing.id, splitChecked(editChecked));
      setEditing(null);
      toast.success('权限集已保存');
      void refresh();
      load();
    } catch (e: unknown) {
      // PATCH 端点未上线时 404；内置角色 4702——服务端消息直接透出
      setSubmitError(e instanceof Error ? e.message : '保存角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.deleteRole(removing.id);
      setRemoving(null);
      toast.success('角色已删除');
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '删除角色失败，请稍后重试');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const permCheckboxList = (
    items: PermItemDto[],
    scopeLevel: 1 | 2,
    current: Set<string>,
    apply: (next: Set<string>) => void,
  ) => {
    const assignable = assignableBy(scopeLevel);
    return (
      <div className="grid grid-cols-2 gap-x-4 gap-y-1.5">
        {items.filter(assignable).map((p) => (
          <label key={p.code} className="flex items-center gap-2 text-sm text-[var(--text)]">
            <input
              type="checkbox"
              checked={current.has(p.code)}
              onChange={() => toggleChecked(current, p.code, apply)}
            />
            <span className="font-mono text-xs">{p.code}</span>
            <span className="rounded border border-[var(--border)] px-1 text-[10px] text-[var(--muted)]">
              {p.scope}
            </span>
          </label>
        ))}
      </div>
    );
  };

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

      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-3xl space-y-4">
          <ErrorBanner message={loadError ?? submitError} />
          <div className="flex items-center justify-between">
            <p className="text-sm text-[var(--muted)]">内置角色只读；自定义角色的权限集决定成员的菜单与操作可用性。</p>
            <RequirePerm code="role:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建角色
              </button>
            </RequirePerm>
          </div>

          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <ListPlaceholder loading={roles === null} empty={roles?.length === 0} emptyText="暂无角色" />
            {roles != null && roles.length > 0 ? (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-[var(--border)] text-left text-[var(--muted)]">
                    <th className="px-4 py-2.5 font-medium">角色</th>
                    <th className="px-4 py-2.5 font-medium">级别</th>
                    <th className="px-4 py-2.5 font-medium">权限码</th>
                    <th className="px-4 py-2.5 font-medium">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {paged.map((r) => (
                    <tr key={r.id} className="border-b border-[var(--border)] last:border-b-0">
                      <td className="px-4 py-2.5 text-[var(--text)]">
                        {r.name || r.code}
                        {r.builtin ? (
                          <span className="ml-2 rounded border border-[var(--border)] px-1 text-[10px] text-[var(--muted)]">
                            内置
                          </span>
                        ) : null}
                      </td>
                      <td className="px-4 py-2.5 text-[var(--muted)]">{r.scope === 1 ? '租户级' : '团队级'}</td>
                      <td className="px-4 py-2.5 text-xs text-[var(--muted)]">
                        {[...r.menuPerms, ...r.resourcePerms].length > 0
                          ? [...r.menuPerms, ...r.resourcePerms].join('、')
                          : '—'}
                      </td>
                      <td className="px-4 py-2.5">
                        <RequirePerm code="role:manage" scope="tenant">
                          {r.builtin ? (
                            <span className="flex items-center gap-3">
                              <span className="text-xs text-[var(--muted)]">只读</span>
                              {/* 复制为新角色（cortex 模式 4）：预填显示名/级别/权限集，代码留空必填 */}
                              <button
                                type="button"
                                className="cursor-pointer text-[var(--accent)] hover:underline"
                                onClick={() => {
                                  setCode('');
                                  setName(`${r.name || r.code}（副本）`);
                                  setScope(r.scope === 1 ? 1 : 2);
                                  setChecked(new Set([...r.menuPerms, ...r.resourcePerms]));
                                  setSubmitError(null);
                                  setCreating(true);
                                }}
                              >
                                复制为新角色
                              </button>
                            </span>
                          ) : (
                            <span className="flex gap-3">
                              <button
                                type="button"
                                className="cursor-pointer text-[var(--accent)] hover:underline"
                                onClick={() => {
                                  setEditing(r);
                                  setEditChecked(new Set([...r.menuPerms, ...r.resourcePerms]));
                                  setSubmitError(null);
                                }}
                              >
                                编辑
                              </button>
                              <button
                                type="button"
                                className="cursor-pointer text-[var(--muted-light)] hover:underline"
                                onClick={() => setRemoving(r)}
                              >
                                删除
                              </button>
                            </span>
                          )}
                        </RequirePerm>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {/* 分页（v2 第四节：恒渲染——空数据也显示，pageSizes 固定，pageSize 变更回第 1 页） */}
            <AppPagination page={page} pageSize={pageSize} total={sortedRoles.length} onPageChange={onPageChange} />
          </div>
        </div>
      </main>

      <Modal
        open={creating}
        title="新建角色"
        onClose={() => {
          setCreating(false);
          setSubmitError(null);
        }}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitCreate()}>
            {submitting ? '创建中…' : '创建'}
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <div className="grid grid-cols-2 gap-4">
            <Field label="角色代码" htmlFor="role-code" hint="标识符，如 reviewer。">
              <input
                id="role-code"
                className="form-control"
                value={code}
                onChange={(e) => setCode(e.target.value)}
              />
            </Field>
            <Field label="显示名" htmlFor="role-name">
              <input
                id="role-name"
                className="form-control"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="缺省与代码一致"
              />
            </Field>
          </div>
          <Field label="级别" htmlFor="role-scope" hint="团队级角色只能勾选团队作用域的权限码。">
            <select
              id="role-scope"
              className="form-control"
              value={scope}
              onChange={(e) => {
                setScope(Number(e.target.value) === 2 ? 2 : 1);
                setChecked((prev) => {
                  if (Number(e.target.value) === 2) {
                    // 切到团队级：清掉已勾的租户码
                    const next = new Set<string>();
                    for (const c of prev) {
                      const item = tree.find((p) => p.code === c);
                      if (item?.scope === 'team') next.add(c);
                    }
                    return next;
                  }
                  return prev;
                });
              }}
            >
              <option value={1}>租户级</option>
              <option value={2}>团队级</option>
            </select>
          </Field>
          <Field label="菜单权限（menu:*）">
            {permCheckboxList(groups.menu, scope, checked, setChecked)}
          </Field>
          <Field label="资源权限">
            {permCheckboxList(groups.resource, scope, checked, setChecked)}
          </Field>
        </div>
      </Modal>

      <Modal
        open={editing != null}
        title="编辑角色权限集"
        onClose={() => setEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitEdit()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <p className="text-sm text-[var(--muted)]">
            调整「{editing?.name || editing?.code}」（{editing?.scope === 1 ? '租户级' : '团队级'}）的权限码；
            保存后该角色全部成员的权限簿立即失效并重拉。
          </p>
          <Field label="菜单权限（menu:*）">
            {permCheckboxList(groups.menu, editing?.scope === 1 ? 1 : 2, editChecked, setEditChecked)}
          </Field>
          <Field label="资源权限">
            {permCheckboxList(groups.resource, editing?.scope === 1 ? 1 : 2, editChecked, setEditChecked)}
          </Field>
        </div>
      </Modal>

      <Modal
        open={removing != null}
        title="删除角色"
        onClose={() => setRemoving(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitRemove()}>
            确认删除
          </button>
        }
      >
        <p className="text-sm text-[var(--text)]">
          删除「{removing?.name || removing?.code}」；仍有成员引用时会被拒绝（内置角色不可删除）。
        </p>
      </Modal>
    </div>
  );
}
