// 租户成员管理（FE1b→批5-1 antd 换装）：工具栏搜索 + Table + 角色名 Tag + joinedAt
// + 行操作 + 移除 antd Modal 危险确认 + message。
// Commit 1 联动：listRoles(tenantId) 新签名（/api/tenants/{tenantId}/roles）。
// 门控：menu:tenant_members；写操作 member:manage（scope tenant）。
// 4701 最后租户管理员保护 / 4705 团队成员必须先属租户——服务端消息透出。
// 批5-1 表单内原生 select 保留（批5-2 随 Form 迁移换 antd Select）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Empty, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { MemberDto, RoleDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { Field } from '@/components/ui';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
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
      render: (_, m) => <Tag color="processing">{m.roleName || roleNameOf(m.roleCode)}</Tag>,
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
        <RequirePerm code="member:manage" scope="tenant">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title="改角色"
              aria-label="改角色"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setRoleEditing(m);
                setEditRoleCode(m.roleCode);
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
      msg.success(`成员「${name}」已添加`);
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
      msg.success('成员角色已更新');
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
      msg.success(`成员「${removing.displayName || removing.username}」已移除`);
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
          <h2>租户成员</h2>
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
            <RequirePerm code="member:manage" scope="tenant">
              <Button type="primary" onClick={() => setAdding(true)}>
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
                        {keyword
                          ? '换个关键词试试'
                          : '点击右上角「添加成员」；账号不存在时会自动建号（初始密码必填）'}
                      </div>
                    </>
                  }
                >
                  {!keyword ? (
                    <RequirePerm code="member:manage" scope="tenant">
                      <Button type="primary" onClick={() => setAdding(true)}>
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
        destroyOnHidden
        title="添加成员"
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
          <Field label="用户名" htmlFor="member-username" hint="账号不存在时将自动建号，此时初始密码必填（至少 8 位）。">
            <Input id="member-username" value={username} onChange={(e) => setUsername(e.target.value)} />
          </Field>
          <Field label="初始密码" htmlFor="member-password">
            <Input id="member-password" type="password" value={password} onChange={(e) => setPassword(e.target.value)} placeholder="仅建号时需要" />
          </Field>
          <Field label="显示名" htmlFor="member-display">
            <Input id="member-display" value={displayName} onChange={(e) => setDisplayName(e.target.value)} />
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
        destroyOnHidden
        title="调整角色"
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

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        destroyOnHidden
        title="移除成员"
        okText="确认移除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`移除「${removing?.displayName || removing?.username}」将同时移除其在本租户全部团队的成员身份；最后一个租户管理员会被拒绝（4701）。`}
        </p>
      </Modal>
    </div>
  );
}
