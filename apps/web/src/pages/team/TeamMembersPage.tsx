// 团队成员管理（A1 Task 5.2 / spec §7）：团队域——列表 + 添加本租户已有成员 + 改角色 + 移除。
// 门控：路由由 menu:team_members 收口；页内写操作按 team:manage_members（scope team）。
// 保护规则可读呈现：4705 团队成员必须是租户成员、4701 最后一个租户管理员保护。
// TODO（后端 Task 4.4 落地后自动通）：/api/teams/{teamId}/members 端点尚未进 main；
// 候选角色暂用就绪端点 /api/roles 过滤团队级（计划 GET /api/teams/{teamId}/roles
// 上线后可整体替换）；候选成员取当前租户成员列表（me 反查 tenantId）。
import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

export function TeamMembersPage() {
  const client = useApi();
  const { teamId } = useParams<{ teamId: string }>();
  const { me, refresh } = useMe();
  const { currentTenant } = usePerm();
  const [members, setMembers] = useState<MemberDto[] | null>(null);
  const [roles, setRoles] = useState<RoleDto[]>([]);
  const [candidates, setCandidates] = useState<MemberDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [userId, setUserId] = useState('');
  const [roleId, setRoleId] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [roleEditing, setRoleEditing] = useState<MemberDto | null>(null);
  const [editRoleId, setEditRoleId] = useState('');
  const [removing, setRemoving] = useState<MemberDto | null>(null);
  const { paged, page, pageSize, onPageChange } = useClientPaging(members ?? []);

  // 页面路由只有 teamId：所属租户优先从 me.teams 反查，回退当前租户上下文
  const tenantId = me?.teams.find((t) => t.id === teamId)?.tenantId ?? currentTenant?.id ?? null;
  const teamRoles = roles.filter((r) => r.scope === 2);

  const load = useCallback(() => {
    if (!teamId) return;
    void client
      .listTeamMembers(teamId)
      .then((rows) => {
        setLoadError(null);
        setMembers(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '成员列表加载失败');
        setMembers([]);
      });
    void client
      .listRoles()
      .then((rows) => setRoles(rows))
      .catch(() => setRoles([]));
  }, [client, teamId]);

  useEffect(() => {
    load();
  }, [load]);

  // 添加弹窗打开时拉本租户成员候选（只允许把已有租户成员拉入团队）
  const openAdd = () => {
    setAdding(true);
    setUserId('');
    setRoleId('');
    setSubmitError(null);
    if (tenantId) {
      void client
        .listTenantMembers(tenantId)
        .then((rows) => setCandidates(rows))
        .catch(() => setCandidates([]));
    } else {
      setCandidates([]);
    }
  };

  const submitAdd = async () => {
    if (!teamId || userId.length === 0 || roleId.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.addTeamMember(teamId, { userId, roleId });
      setAdding(false);
      toast.success('成员已添加');
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '添加成员失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRoleChange = async () => {
    if (!teamId || !roleEditing || editRoleId.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.updateTeamMemberRole(teamId, roleEditing.userId, editRoleId);
      setRoleEditing(null);
      toast.success('角色已调整');
      void refresh();
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '改角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!teamId || !removing || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.removeTeamMember(teamId, removing.userId);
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
          <h2>团队成员</h2>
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
            <p className="text-sm text-[var(--muted)]">只能添加本租户已有成员；团队角色决定成员在本团队的操作可用性。</p>
            <RequirePerm code="team:manage_members" scope="team">
              <button type="button" className="btn-primary" onClick={openAdd}>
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
                        <RequirePerm code="team:manage_members" scope="team">
                          <span className="flex gap-3">
                            <button
                              type="button"
                              className="cursor-pointer text-[var(--accent)] hover:underline"
                              onClick={() => {
                                setRoleEditing(m);
                                setEditRoleId(m.roleId);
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
        title="添加团队成员"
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
          <Field label="候选成员" htmlFor="team-member-user" hint="仅本租户已有成员可拉入团队。">
            <select
              id="team-member-user"
              className="form-control"
              value={userId}
              onChange={(e) => setUserId(e.target.value)}
            >
              <option value="">选择成员…</option>
              {candidates.map((c) => (
                <option key={c.userId} value={c.userId}>
                  {c.displayName || c.username || c.userId}
                </option>
              ))}
            </select>
          </Field>
          <Field label="团队角色" htmlFor="team-member-role">
            <select
              id="team-member-role"
              className="form-control"
              value={roleId}
              onChange={(e) => setRoleId(e.target.value)}
            >
              <option value="">选择团队级角色…</option>
              {teamRoles.map((r) => (
                <option key={r.id} value={r.id}>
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
            调整「{roleEditing?.displayName || roleEditing?.username}」在当前团队的角色。
          </p>
          <Field label="团队角色" htmlFor="team-member-role-edit">
            <select
              id="team-member-role-edit"
              className="form-control"
              value={editRoleId}
              onChange={(e) => setEditRoleId(e.target.value)}
            >
              <option value="">选择团队级角色…</option>
              {teamRoles.map((r) => (
                <option key={r.id} value={r.id}>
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
          移除「{removing?.displayName || removing?.username}」在本团队的身份（租户成员身份保留）。
        </p>
      </Modal>
    </div>
  );
}
