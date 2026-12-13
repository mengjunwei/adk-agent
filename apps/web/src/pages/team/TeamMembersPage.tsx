// 团队成员管理（FE1b 草稿·Commit 2）：DataTable + 角色直连 listTeamRoles（4.4 新端点，
// 替代 listRoles 过滤）+ 移除 ConfirmDialog + toast。
// 门控：menu:team_members；写操作 team:manage_members（scope team）。
// 4705 团队成员必须是租户成员——服务端消息透出。放行后替换 TeamMembersPage.tsx。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { formatTime } from '@/utils/format';

export function TeamMembersPage() {
  const client = useApi();
  const { teamId } = useParams<{ teamId: string }>();
  const { me, refresh } = useMe();
  const { currentTenant } = usePerm();
  const [members, setMembers] = useState<MemberDto[] | null>(null);
  const [teamRoles, setTeamRoles] = useState<RoleDto[]>([]);
  const [candidates, setCandidates] = useState<MemberDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [adding, setAdding] = useState(false);
  const [userId, setUserId] = useState('');
  const [roleId, setRoleId] = useState('');
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [roleEditing, setRoleEditing] = useState<MemberDto | null>(null);
  const [editRoleId, setEditRoleId] = useState('');
  const [removing, setRemoving] = useState<MemberDto | null>(null);

  // 页面路由只有 teamId：所属租户优先从 me.teams 反查，回退当前租户上下文
  const tenantId = me?.teams.find((t) => t.id === teamId)?.tenantId ?? currentTenant?.id ?? null;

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
    // 4.4 新端点：本租户团队级角色清单（team:manage_members），替代 listRoles 过滤
    void client
      .listTeamRoles(teamId)
      .then(setTeamRoles)
      .catch(() => setTeamRoles([]));
  }, [client, teamId]);

  useEffect(() => {
    load();
  }, [load]);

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
      render: (m) => <Tag tone="accent">{m.roleName || m.roleCode}</Tag>,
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
        <RequirePerm code="team:manage_members" scope="team">
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="pencil"
              label="改角色"
              onClick={() => {
                setRoleEditing(m);
                setEditRoleId(m.roleId);
                setDialogError(null);
              }}
            />
            <IconBtn icon="trash" label="移除" tone="danger" onClick={() => setRemoving(m)} />
          </span>
        </RequirePerm>
      ),
    },
  ];

  // 添加弹窗打开时拉本租户成员候选（只允许把已有租户成员拉入团队）
  const openAdd = () => {
    setAdding(true);
    setUserId('');
    setRoleId('');
    setDialogError(null);
    if (tenantId) {
      void client
        .listTenantMembers(tenantId)
        .then(setCandidates)
        .catch(() => setCandidates([]));
    } else {
      setCandidates([]);
    }
  };

  const submitAdd = async () => {
    if (!teamId || userId.length === 0 || roleId.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.addTeamMember(teamId, { userId, roleId });
      setAdding(false);
      toast.success('成员已加入团队');
      void refresh();
      load();
    } catch (e: unknown) {
      // 4705 团队成员必须是租户成员——服务端消息透出
      setDialogError(e instanceof Error ? e.message : '添加成员失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRoleChange = async () => {
    if (!teamId || !roleEditing || editRoleId.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateTeamMemberRole(teamId, roleEditing.userId, editRoleId);
      setRoleEditing(null);
      toast.success('成员角色已更新');
      void refresh();
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '改角色失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!teamId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.removeTeamMember(teamId, removing.userId);
      toast.success(`成员「${removing.displayName || removing.username}」已移出团队`);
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
          <h2>团队成员</h2>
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
            <RequirePerm code="team:manage_members" scope="team">
              <button type="button" className="btn-primary" onClick={openAdd}>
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
              hint={keyword ? '换个关键词试试' : '点击右上角「添加成员」把本租户已有成员拉入团队'}
              action={
                !keyword ? (
                  <RequirePerm code="team:manage_members" scope="team">
                    <button type="button" className="btn-primary" onClick={openAdd}>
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
        title="添加团队成员"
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
          <Field label="候选成员" htmlFor="team-member-user" hint="仅本租户已有成员可拉入团队（4705）。">
            <select id="team-member-user" className="form-control" value={userId} onChange={(e) => setUserId(e.target.value)}>
              <option value="">选择成员…</option>
              {candidates
                .filter((c) => !members?.some((m) => m.userId === c.userId))
                .map((c) => (
                  <option key={c.userId} value={c.userId}>
                    {c.displayName || c.username || c.userId}
                  </option>
                ))}
            </select>
          </Field>
          <Field label="团队角色" htmlFor="team-member-role">
            <select id="team-member-role" className="form-control" value={roleId} onChange={(e) => setRoleId(e.target.value)}>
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
          <ErrorBanner message={dialogError} />
          <p className="text-sm text-[var(--muted)]">
            调整「{roleEditing?.displayName || roleEditing?.username}」在当前团队的角色。
          </p>
          <Field label="团队角色" htmlFor="team-member-role-edit">
            <select id="team-member-role-edit" className="form-control" value={editRoleId} onChange={(e) => setEditRoleId(e.target.value)}>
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

      <ConfirmDialog
        open={removing != null}
        title="移除成员"
        message={`移除「${removing?.displayName || removing?.username}」在本团队的身份（租户成员身份保留）。`}
        confirmText="确认移除"
        danger
        submitting={submitting}
        onConfirm={() => void submitRemove()}
        onClose={() => setRemoving(null)}
      />
    </div>
  );
}
