// 租户成员管理（FE1b 草稿·Commit 2）：工具栏搜索 + DataTable + 角色名 Tag + joinedAt
// + IconBtn 行操作 + 移除 ConfirmDialog + toast。
// Commit 1 联动：listRoles(tenantId) 新签名（/api/tenants/{tenantId}/roles）。
// 门控：menu:tenant_members；写操作 member:manage（scope tenant）。
// 4701 最后租户管理员保护 / 4705 团队成员必须先属租户——服务端消息透出。
// 放行后替换 TenantMembersPage.tsx。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { formatTime } from '@/utils/format';

export function TenantMembersPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { refresh } = useMe();
  const [members, setMembers] = useState<MemberDto[] | null>(null);
  const [roles, setRoles] = useState<RoleDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [adding, setAdding] = useState(false);
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [roleCode, setRoleCode] = useState('');
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [roleEditing, setRoleEditing] = useState<MemberDto | null>(null);
  const [editRoleCode, setEditRoleCode] = useState('');
  const [removing, setRemoving] = useState<MemberDto | null>(null);

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listTenantMembers(tenantId)
      .then((rows) => {
        setLoadError(null);
        setMembers(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '成员列表加载失败');
        setMembers([]);
      });
    // 角色下拉数据源（Commit 1 后 /api/tenants/{tenantId}/roles）：失败静默（下拉留空 + 提示）
    void client
      .listRoles(tenantId)
      .then(setRoles)
      .catch(() => setRoles([]));
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const tenantRoles = roles.filter((r) => r.scope === 1);
  const roleNameOf = useCallback(
    (code: string) => tenantRoles.find((r) => r.code === code)?.name ?? code,
    [tenantRoles],
  );

  const filtered = useMemo(() => {
    const rows = members ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (m) =>
        m.displayName.toLowerCase().includes(k) ||
        (m.username ?? '').toLowerCase().includes(k) ||
        m.roleCode.toLowerCase().includes(k),
    );
  }, [members, keyword]);

  const pager = useClientPage(filtered);

  const columns: Column<MemberDto>[] = [
    {
      key: 'displayName',
      header: '成员',
      className: 'min-w-[160px]',
      render: (m) => <span className="cell-title">{m.displayName || '—'}</span>,
    },
    {
      key: 'username',
      header: '用户名',
      className: 'min-w-[140px]',
      render: (m) => <span className="cell-muted">{m.username ?? '—'}</span>,
    },
    {
      key: 'role',
      header: '角色',
      className: 'w-36',
      render: (m) => <Tag tone="accent">{m.roleName || roleNameOf(m.roleCode)}</Tag>,
    },
    {
      key: 'joinedAt',
      header: '加入时间',
      className: 'w-44',
      render: (m) => <span className="cell-muted">{formatTime(m.joinedAt)}</span>,
    },
    {
      key: 'actions',
      header: '操作',
      className: 'w-28 text-center',
      render: (m) => (
        <RequirePerm code="member:manage" scope="tenant">
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="pencil"
              label="改角色"
              onClick={() => {
                setRoleEditing(m);
                setEditRoleCode(m.roleCode);
                setDialogError(null);
              }}
            />
            <IconBtn icon="trash" label="移除" tone="danger" onClick={() => setRemoving(m)} />
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitAdd = async () => {
    const name = username.trim();
    if (!tenantId || name.length === 0 || roleCode.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.addTenantMember(tenantId, {
        username: name,
        roleCode,
        password: password.length > 0 ? password : undefined,
        displayName: displayName.trim() || undefined,
      });
      setAdding(false);
      setUsername('');
      setPassword('');
      setDisplayName('');
      setRoleCode('');
      toast.success(`成员「${name}」已添加`);
      // 成员/角色变更成功 → 重拉 me（服务端已 invalidate_user，前端只重拉）
      void refresh();
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '添加成员失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRoleChange = async () => {
    if (!tenantId || !roleEditing || editRoleCode.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateTenantMemberRole(tenantId, roleEditing.userId, editRoleCode);
      setRoleEditing(null);
      toast.success('成员角色已更新');
      void refresh();
      load();
    } catch (e: unknown) {
      // 4701 最后一个租户管理员不可降级——服务端中文消息直接透出
      setDialogError(e instanceof Error ? e.message : '改角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!tenantId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.removeTenantMember(tenantId, removing.userId);
      toast.success(`成员「${removing.displayName || removing.username}」已移除`);
      setRemoving(null);
      void refresh();
      load();
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '移除成员失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>租户成员</h2>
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
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索成员、用户名或角色…" />
              <Tag tone="accent">共 {members?.length ?? 0} 人</Tag>
            </>
          }
          right={
            <RequirePerm code="member:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setAdding(true)}>
                添加成员
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={members === null ? null : pager.pageRows}
          rowKey={(m) => m.userId}
          empty={
            <EmptyState
              icon="users"
              title={keyword ? '没有匹配的成员' : '暂无成员'}
              hint={keyword ? '换个关键词试试' : '点击右上角「添加成员」；账号不存在时会自动建号（初始密码必填）'}
              action={
                !keyword ? (
                  <RequirePerm code="member:manage" scope="tenant">
                    <button type="button" className="btn-primary" onClick={() => setAdding(true)}>
                      添加成员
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
        open={adding}
        title="添加成员"
        onClose={() => {
          setAdding(false);
          setDialogError(null);
        }}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitAdd()}>
            {submitting ? '提交中…' : '添加'}
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <Field label="用户名" htmlFor="member-username" hint="账号不存在时将自动建号，此时初始密码必填（至少 8 位）。">
            <input id="member-username" className="form-control" value={username} onChange={(e) => setUsername(e.target.value)} />
          </Field>
          <Field label="初始密码" htmlFor="member-password">
            <input id="member-password" type="password" className="form-control" value={password} onChange={(e) => setPassword(e.target.value)} placeholder="仅建号时需要" />
          </Field>
          <Field label="显示名" htmlFor="member-display">
            <input id="member-display" className="form-control" value={displayName} onChange={(e) => setDisplayName(e.target.value)} />
          </Field>
          <Field label="角色" htmlFor="member-role">
            <select id="member-role" className="form-control" value={roleCode} onChange={(e) => setRoleCode(e.target.value)}>
              <option value="">选择租户级角色…</option>
              {tenantRoles.map((r) => (
                <option key={r.id} value={r.code}>
                  {r.name || r.code}
                </option>
              ))}
            </select>
          </Field>
        </div>
      </Modal>

      <Modal
        open={roleEditing != null}
        title="调整角色"
        onClose={() => setRoleEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitRoleChange()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <p className="text-sm text-[var(--muted)]">
            调整「{roleEditing?.displayName || roleEditing?.username}」在当前租户的角色。
          </p>
          <Field label="角色" htmlFor="member-role-edit">
            <select id="member-role-edit" className="form-control" value={editRoleCode} onChange={(e) => setEditRoleCode(e.target.value)}>
              <option value="">选择租户级角色…</option>
              {tenantRoles.map((r) => (
                <option key={r.id} value={r.code}>
                  {r.name || r.code}
                </option>
              ))}
            </select>
          </Field>
        </div>
      </Modal>

      <ConfirmDialog
        open={removing != null}
        title="移除成员"
        message={`移除「${removing?.displayName || removing?.username}」将同时移除其在本租户全部团队的成员身份；最后一个租户管理员会被拒绝（4701）。`}
        confirmText="确认移除"
        danger
        submitting={submitting}
        onConfirm={() => void submitRemove()}
        onClose={() => setRemoving(null)}
      />
    </div>
  );
}
