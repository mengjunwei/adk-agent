// 租户成员管理（A1 Task 5.2 / spec §7）：租户域——列表 + 添加（不存在则建号）+ 改角色 + 移除。
// 门控：路由由 menu:tenant_members 收口；页内写操作按 member:manage（scope tenant）。
// 保护规则可读呈现：4701 最后一个租户管理员不可移除/降级、4705 成员必须先属于该租户、
// 1001 参数错误——服务端消息面向用户直接透出。
// TODO（后端 Task 4.4 落地后自动通）：/api/tenants/{tenantId}/members 端点尚未进 main。
import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

export function TenantMembersPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { refresh } = useMe();
  const [members, setMembers] = useState<MemberDto[] | null>(null);
  const [roles, setRoles] = useState<RoleDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [roleCode, setRoleCode] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [roleEditing, setRoleEditing] = useState<MemberDto | null>(null);
  const [editRoleCode, setEditRoleCode] = useState('');
  const [removing, setRemoving] = useState<MemberDto | null>(null);
  const { paged, page, pageSize, onPageChange } = useClientPaging(members ?? []);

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
    // 角色下拉数据源（就绪端点 /api/roles：请求租户上下文）：失败静默（下拉留空 + 添加不可用提示）
    void client
      .listRoles()
      .then((rows) => {
        setRoles(rows);
      })
      .catch(() => {
        setRoles([]);
      });
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const tenantRoles = roles.filter((r) => r.scope === 1);

  const submitAdd = async () => {
    const name = username.trim();
    if (!tenantId || name.length === 0 || roleCode.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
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
      toast.success('成员已添加');
      // 成员/角色变更成功 → 重拉 me（服务端已 invalidate_user，前端只重拉）
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '添加成员失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRoleChange = async () => {
    if (!tenantId || !roleEditing || editRoleCode.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.updateTenantMemberRole(tenantId, roleEditing.userId, editRoleCode);
      setRoleEditing(null);
      toast.success('角色已调整');
      void refresh();
      load();
    } catch (e: unknown) {
      // 4701 最后一个租户管理员不可降级——服务端中文消息直接透出
      setSubmitError(e instanceof Error ? e.message : '改角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!tenantId || !removing || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.removeTenantMember(tenantId, removing.userId);
      setRemoving(null);
      toast.success('成员已移除');
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '移除成员失败，请稍后重试');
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

      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-3xl space-y-4">
          <ErrorBanner message={loadError ?? submitError} />
          <div className="flex items-center justify-between">
            <p className="text-sm text-[var(--muted)]">成员角色决定其租户权限集；最后一个租户管理员不可移除或降级。</p>
            <RequirePerm code="member:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setAdding(true)}>
                添加成员
              </button>
            </RequirePerm>
          </div>

          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <ListPlaceholder loading={members === null} empty={members?.length === 0} emptyText="暂无成员" />
            {members != null && members.length > 0 ? (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-[var(--border)] text-left text-[var(--muted)]">
                    <th className="px-4 py-2.5 font-medium">成员</th>
                    <th className="px-4 py-2.5 font-medium">用户名</th>
                    <th className="px-4 py-2.5 font-medium">角色</th>
                    <th className="px-4 py-2.5 font-medium">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {paged.map((m) => (
                    <tr key={m.userId} className="border-b border-[var(--border)] last:border-b-0">
                      <td className="px-4 py-2.5 text-[var(--text)]">{m.displayName || '—'}</td>
                      <td className="px-4 py-2.5 text-[var(--muted)]">{m.username ?? '—'}</td>
                      <td className="px-4 py-2.5 text-[var(--text)]">{m.roleName || m.roleCode}</td>
                      <td className="px-4 py-2.5">
                        <RequirePerm code="member:manage" scope="tenant">
                          <span className="flex gap-3">
                            <button
                              type="button"
                              className="cursor-pointer text-[var(--accent)] hover:underline"
                              onClick={() => {
                                setRoleEditing(m);
                                setEditRoleCode(m.roleCode);
                                setSubmitError(null);
                              }}
                            >
                              改角色
                            </button>
                            <button
                              type="button"
                              className="cursor-pointer text-[var(--muted-light)] hover:underline"
                              onClick={() => setRemoving(m)}
                            >
                              移除
                            </button>
                          </span>
                        </RequirePerm>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {/* 分页（v2 第四节：恒渲染——空数据也显示，pageSizes 固定，pageSize 变更回第 1 页） */}
            <AppPagination page={page} pageSize={pageSize} total={members?.length ?? 0} onPageChange={onPageChange} />

          </div>
        </div>
      </main>

      <Modal
        open={adding}
        title="添加成员"
        onClose={() => {
          setAdding(false);
          setSubmitError(null);
        }}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitAdd()}>
            {submitting ? '提交中…' : '添加'}
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <Field label="用户名" htmlFor="member-username" hint="账号不存在时将自动建号，此时初始密码必填。">
            <input
              id="member-username"
              className="form-control"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
            />
          </Field>
          <Field label="初始密码" htmlFor="member-password">
            <input
              id="member-password"
              type="password"
              className="form-control"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="仅建号时需要"
            />
          </Field>
          <Field label="显示名" htmlFor="member-display">
            <input
              id="member-display"
              className="form-control"
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
            />
          </Field>
          <Field label="角色" htmlFor="member-role">
            <select
              id="member-role"
              className="form-control"
              value={roleCode}
              onChange={(e) => setRoleCode(e.target.value)}
            >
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
          <ErrorBanner message={submitError} />
          <p className="text-sm text-[var(--muted)]">
            调整「{roleEditing?.displayName || roleEditing?.username}」在当前租户的角色。
          </p>
          <Field label="角色" htmlFor="member-role-edit">
            <select
              id="member-role-edit"
              className="form-control"
              value={editRoleCode}
              onChange={(e) => setEditRoleCode(e.target.value)}
            >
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
        open={removing != null}
        title="移除成员"
        onClose={() => setRemoving(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitRemove()}>
            确认移除
          </button>
        }
      >
        <p className="text-sm text-[var(--text)]">
          移除「{removing?.displayName || removing?.username}」将同时移除其在本租户全部团队的成员身份。
        </p>
      </Modal>
    </div>
  );
}
