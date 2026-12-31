// 团队成员管理（FE1b→批5-1 antd 换装）：Table + 角色直连 listTeamRoles（4.4 新端点，
// 替代 listRoles 过滤）+ 移除 antd Modal 危险确认 + message。UserSelector 自研保留。
// 门控：menu:team_members；写操作 team:manage_members（scope team）。
// 4705 团队成员必须是租户成员——服务端消息透出。
// 批5-1 表单内原生 select 保留（批5-2 随 Form 迁移换 antd Select）。
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router';
import { Alert, Button, Form, Input, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { useOwnershipView } from '@/auth/ownershipView';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { UserSelector } from '@/components/UserSelector';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function TeamMembersPage() {
  const client = useApi();
  const [searchParams, setSearchParams] = useSearchParams();
  const { me, refresh } = useMe();
  const { currentTenant } = usePerm();
  const [members, setMembers] = useState<MemberDto[] | null>(null);
  const [teamRoles, setTeamRoles] = useState<RoleDto[]>([]);
  const [candidates, setCandidates] = useState<MemberDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [adding, setAdding] = useState(false);
  const [userId, setUserId] = useState('');
  const [addForm] = Form.useForm<{ roleId: string }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [roleEditing, setRoleEditing] = useState<MemberDto | null>(null);
  const [roleEditForm] = Form.useForm<{ roleId: string }>();
  const [removing, setRemoving] = useState<MemberDto | null>(null);

  // 团队语境（item 45 FE-5 平路径化 / D-4）：路由不再携带 teamId 参——?teamId=
  // 显式选团队（旧 /teams/:teamId/members redirect 携带该 query 保深链）；缺省
  // 回落首个持 menu:team_members 码的团队 → 首个团队（多团队页内选择器切换）。
  const teams = me?.teams ?? [];
  const queryTeamId = searchParams.get('teamId');
  const teamId =
    queryTeamId != null && teams.some((t) => t.id === queryTeamId)
      ? queryTeamId
      : (teams.find((t) => t.perms.includes('menu:team_members'))?.id ?? teams[0]?.id ?? null);
  // 所属租户优先从 me.teams 反查，回退当前租户上下文
  const tenantId = teams.find((t) => t.id === teamId)?.tenantId ?? currentTenant?.id ?? null;
  // 租户列三档显隐（item 45 FE-1 单源化：定域页行同租户——显式体现行内归宿，
  // 行值=页面级租户（teamId 反查），名称经 me.tenants join）
  const { multiTenant } = useOwnershipView();
  const tenantName = tenantId ? me?.tenants.find((t) => t.id === tenantId)?.name ?? '—' : '—';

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
    // 租户列（E 件定域页归宿显式化）——三档数据驱动（行同租户，multiTenant 才显）
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 150,
            ellipsis: true,
            render: () => <span className="text-xs">{tenantName}</span>,
          } as ColumnsType<MemberDto>[number],
        ]
      : []),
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

  // W-NEW-11 邀请一步化 UI 闭环：候选源=全平台用户目录搜索（directory-users，
  // 租户管理员拉全局新账号入团队，一步化入本团队）；关键词防抖 300ms 上抛
  const searchTimer = useRef<number | null>(null);
  const searchDirectory = useCallback(
    (kw: string) => {
      if (!tenantId) return;
      if (searchTimer.current != null) window.clearTimeout(searchTimer.current);
      searchTimer.current = window.setTimeout(() => {
        void client
          .listDirectoryUsers(tenantId, { q: kw.trim() || undefined, limit: 20 })
          .then((rows) =>
            setCandidates(
              rows.map((u) => ({
                userId: u.id,
                username: u.username,
                displayName: u.displayName,
                roleId: '',
                roleCode: '',
                roleName: '',
                joinedAt: '',
              })),
            ),
          )
          .catch(() => setCandidates([]));
      }, 300);
    },
    [client, tenantId],
  );

  const openAdd = () => {
    setAdding(true);
    setUserId('');
    addForm.resetFields();
    setDialogError(null);
    // 远程搜索模式：候选=关键词搜索结果（初始为空，引导输入关键词）
    setCandidates([]);
  };

  const submitAdd = async (values: { roleId: string }) => {
    if (!teamId || userId.length === 0 || values.roleId.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.addTeamMember(teamId, { userId, roleId: values.roleId });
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

  const submitRoleChange = async (values: { roleId: string }) => {
    if (!teamId || !roleEditing || values.roleId.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateTeamMemberRole(teamId, roleEditing.userId, values.roleId);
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
              {teams.length > 1 ? (
                // FE-5 平路径化：团队语境由页内显式选择器承载（多团队才渲染；
                // 选择写入 ?teamId= 保持刷新/分享一致）
                <Select
                  aria-label="选择团队"
                  className="min-w-36"
                  virtual={false}
                  value={teamId ?? undefined}
                  onChange={(v: string) => setSearchParams({ teamId: v }, { replace: true })}
                  options={teams.map((t) => ({
                    value: t.id,
                    label: multiTenant ? `${t.tenantName} / ${t.name}` : t.name,
                  }))}
                />
              ) : null}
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
                <EmptyState
                  icon="users"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的成员' : '暂无成员'}
                  hint={keyword ? '换个关键词或调整筛选条件试试' : '点击右上角「添加成员」把本租户已有成员拉入团队'}
                  action={
                    !keyword ? (
                      <RequirePerm code="team:manage_members" scope="tenant">
                        <Button type="primary" onClick={openAdd}>
                          添加成员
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
        open={adding}
        title="添加团队成员"
        destroyOnHidden
        onCancel={() => {
          setAdding(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => addForm.submit()}>
            添加
          </Button>
        }
      >
        <Form form={addForm} layout="vertical" onFinish={submitAdd}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="候选成员" extra="支持搜索全平台用户，已在团队内的成员自动排除。">
            <UserSelector
              candidates={candidates}
              exclude={members?.map((m) => m.userId) ?? []}
              value={userId}
              onChange={setUserId}
              onKeywordChange={searchDirectory}
              emptyText="输入关键词搜索全平台用户（搜到即可拉入团队）"
            />
          </Form.Item>
          <Form.Item label="团队角色" name="roleId" rules={[{ required: true, message: '请选择团队级角色' }]}>
            <Select
              className="w-full"
              virtual={false}
              placeholder="选择团队级角色…"
              options={teamRoles.map((r) => ({ value: r.id, label: r.name || r.code }))}
            />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={roleEditing != null}
        title="调整角色"
        destroyOnHidden
        onCancel={() => setRoleEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => roleEditForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={roleEditForm} layout="vertical" onFinish={submitRoleChange}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <p className="text-sm text-[var(--muted)]">
            调整「{roleEditing?.displayName || roleEditing?.username}」在当前团队的角色。
          </p>
          <Form.Item label="团队角色" name="roleId" initialValue={roleEditing?.roleId} rules={[{ required: true, message: '请选择团队级角色' }]}>
            <Select
              className="w-full"
              virtual={false}
              placeholder="选择团队级角色…"
              options={teamRoles.map((r) => ({ value: r.id, label: r.name || r.code }))}
            />
          </Form.Item>
        </Form>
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
