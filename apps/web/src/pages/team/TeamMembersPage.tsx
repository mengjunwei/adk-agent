// 团队成员管理（FE1b→批5-1 antd 换装）：Table + 角色直连 listTeamRoles（4.4 新端点，
// 替代 listRoles 过滤）+ 移除 antd Modal 危险确认 + message。UserSelector 自研保留。
// 门控：menu:team_members；写操作 team:manage_members（scope team）。
// 4705 团队成员必须是租户成员——服务端消息透出。
// 批5-1 表单内原生 select 保留（批5-2 随 Form 迁移换 antd Select）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Empty, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { Field } from '@/components/ui';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { UserSelector } from '@/components/UserSelector';
import { msg } from '@/feedback';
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

  const columns: ColumnsType<MemberDto> = [
    {
      title: '成员',
      dataIndex: 'displayName',
      ellipsis: true,
      render: (_, m) => <span className="cell-title">{m.displayName || '—'}</span>,
    },
    {
      title: '用户名',
      dataIndex: 'username',
      ellipsis: true,
      render: (_, m) => <span className="cell-muted">{m.username ?? '—'}</span>,
    },
    {
      title: '角色',
      dataIndex: 'roleCode',
      width: 144,
      render: (_, m) => <Tag color="processing">{m.roleName || m.roleCode}</Tag>,
    },
    {
      title: '加入时间',
      dataIndex: 'joinedAt',
      width: 176,
      render: (_, m) => <span className="cell-muted">{formatTime(m.joinedAt)}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 112,
      align: 'center',
      render: (_, m) => (
        <RequirePerm code="team:manage_members" scope="team">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title="改角色"
              aria-label="改角色"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setRoleEditing(m);
                setEditRoleId(m.roleId);
                setDialogError(null);
              }}
            />
            <Button
              type="text"
              size="small"
              danger
              title="移除"
              aria-label="移除"
              icon={<Icon name="trash" size={15} />}
              onClick={() => setRemoving(m)}
            />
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
      msg.success('成员已加入团队');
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
      msg.success('成员角色已更新');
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
      msg.success(`成员「${removing.displayName || removing.username}」已移出团队`);
      setRemoving(null);
      void refresh();
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '移除成员失败');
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
                placeholder="搜索成员、用户名或角色…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {members?.length ?? 0} 人</Tag>
            </>
          }
          right={
            <RequirePerm code="team:manage_members" scope="team">
              <Button type="primary" onClick={openAdd}>
                添加成员
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={members === null ? undefined : pager.pageRows}
            rowKey="userId"
            loading={members === null}
            pagination={false}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的成员' : '暂无成员'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword ? '换个关键词试试' : '点击右上角「添加成员」把本租户已有成员拉入团队'}
                      </div>
                    </>
                  }
                >
                  {!keyword ? (
                    <RequirePerm code="team:manage_members" scope="team">
                      <Button type="primary" onClick={openAdd}>
                        添加成员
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
        open={adding}
        title="添加团队成员"
        destroyOnHidden
        onCancel={() => {
          setAdding(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => void submitAdd()}>
            添加
          </Button>
        }
      >
        <div className="space-y-4">
          {dialogError ? <Alert type="error" showIcon message={dialogError} /> : null}
          <Field label="候选成员" hint="仅本租户已有成员可拉入团队（4705）；支持搜索，已在团队内的成员自动排除。">
            <UserSelector
              candidates={candidates}
              exclude={members?.map((m) => m.userId) ?? []}
              value={userId}
              onChange={setUserId}
              emptyText="本租户没有可拉入的成员"
            />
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
        destroyOnHidden
        onCancel={() => setRoleEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => void submitRoleChange()}>
            保存
          </Button>
        }
      >
        <div className="space-y-4">
          {dialogError ? <Alert type="error" showIcon message={dialogError} /> : null}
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

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        title="移除成员"
        okText="确认移除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`移除「${removing?.displayName || removing?.username}」在本团队的身份（租户成员身份保留）。`}
        </p>
      </Modal>
    </div>
  );
}
