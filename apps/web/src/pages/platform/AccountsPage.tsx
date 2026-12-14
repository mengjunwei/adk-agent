// 账号管理（FE1b→批5-1 antd 换装）：工具栏搜索 + Table + 分页 + Tag 化 + 行操作
// （编辑：显示名/密码/平台管理员；停用/启用；删除 antd Modal 危险确认）。
// 契约：/api/platform/users（4.4 定稿）；AccountDto{isPlatformAdmin,disabled,createdAt}。
// 门控：menu:accounts 收口；写操作 user:manage（scope platform）。4704 最后平台
// 管理员保护——服务端消息透出。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Empty, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { AccountDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { Field } from '@/components/ui';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function AccountsPage() {
  const client = useApi();
  const [accounts, setAccounts] = useState<AccountDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<AccountDto | null>(null);
  const [editName, setEditName] = useState('');
  const [editPassword, setEditPassword] = useState('');
  const [editAdmin, setEditAdmin] = useState(false);
  const [removing, setRemoving] = useState<AccountDto | null>(null);

  const load = useCallback(() => {
    void client
      .listAccounts()
      .then((rows) => {
        setLoadError(null);
        setAccounts(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '账号列表加载失败');
        setAccounts([]);
      });
  }, [client]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = accounts ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (a) =>
        (a.username ?? '').toLowerCase().includes(k) ||
        a.displayName.toLowerCase().includes(k),
    );
  }, [accounts, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<AccountDto> = [
    {
      title: '用户名',
      dataIndex: 'username',
      ellipsis: true,
      render: (_, a) => <span className="cell-title">{a.username ?? '（已删除）'}</span>,
    },
    {
      title: '显示名',
      dataIndex: 'displayName',
      ellipsis: true,
      render: (_, a) => <span>{a.displayName || '—'}</span>,
    },
    {
      title: '身份',
      dataIndex: 'isPlatformAdmin',
      width: 128,
      render: (_, a) =>
        a.isPlatformAdmin ? <Tag color="processing">平台管理员</Tag> : <Tag>普通账号</Tag>,
    },
    {
      title: '状态',
      dataIndex: 'disabled',
      width: 96,
      align: 'center',
      render: (_, a) =>
        a.disabled ? <Tag color="error">已停用</Tag> : <Tag color="success">启用</Tag>,
    },
    {
      title: '创建时间',
      dataIndex: 'createdAt',
      width: 176,
      render: (_, a) => <span className="cell-muted">{formatTime(a.createdAt)}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 140,
      align: 'center',
      render: (_, a) => (
        <RequirePerm code="user:manage" scope="platform">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title="编辑"
              aria-label="编辑"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setEditing(a);
                setEditName(a.displayName);
                setEditPassword('');
                setEditAdmin(a.isPlatformAdmin);
                setDialogError(null);
              }}
            />
            <Button
              type="text"
              size="small"
              danger={!a.disabled}
              title={a.disabled ? '启用' : '停用'}
              aria-label={a.disabled ? '启用' : '停用'}
              icon={<Icon name="power" size={15} />}
              onClick={() => void toggleDisabled(a)}
            />
            <Button
              type="text"
              size="small"
              danger
              title="删除"
              aria-label="删除"
              icon={<Icon name="trash" size={15} />}
              onClick={() => setRemoving(a)}
            />
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async () => {
    const name = username.trim();
    if (name.length === 0 || password.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createAccount({ username: name, password, displayName: displayName.trim() || undefined });
      setCreating(false);
      setUsername('');
      setPassword('');
      setDisplayName('');
      msg.success(`账号「${name}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建账号失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async () => {
    if (!editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateAccount(editing.id, {
        displayName: editName.trim() || undefined,
        password: editPassword.length > 0 ? editPassword : undefined,
        platformAdmin: editAdmin !== editing.isPlatformAdmin ? editAdmin : undefined,
      });
      setEditing(null);
      msg.success('账号已更新');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '更新账号失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const toggleDisabled = async (a: AccountDto) => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await client.updateAccount(a.id, { disabled: !a.disabled });
      msg.success(a.disabled ? `「${a.displayName || a.username}」已启用` : `「${a.displayName || a.username}」已停用`);
      load();
    } catch (e: unknown) {
      // 4704 最后平台管理员不可停用——服务端消息直接透出
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteAccount(removing.id);
      msg.success(`账号「${removing.displayName || removing.username}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除账号失败');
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
          <h2>账号管理</h2>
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
                placeholder="搜索用户名或显示名…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {accounts?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="user:manage" scope="platform">
              <Button type="primary" onClick={() => setCreating(true)}>
                新建账号
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={accounts === null ? undefined : pager.pageRows}
            rowKey="id"
            loading={accounts === null}
            pagination={false}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的账号' : '暂无账号'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword ? '换个关键词试试' : '点击右上角「新建账号」创建第一个平台账号'}
                      </div>
                    </>
                  }
                >
                  {!keyword ? (
                    <RequirePerm code="user:manage" scope="platform">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建账号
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
        open={creating}
        destroyOnHidden
        title="新建账号"
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => void submitCreate()}>
            创建
          </Button>
        }
      >
        <div className="space-y-4">
          {dialogError ? <Alert type="error" showIcon message={dialogError} /> : null}
          <Field label="用户名" htmlFor="account-username">
            <Input id="account-username" value={username} onChange={(e) => setUsername(e.target.value)} placeholder="登录名（全局唯一）" />
          </Field>
          <Field label="初始密码" htmlFor="account-password" hint="至少 8 位。">
            <Input id="account-password" type="password" value={password} onChange={(e) => setPassword(e.target.value)} />
          </Field>
          <Field label="显示名" htmlFor="account-display" hint="可选；缺省与用户名一致。">
            <Input id="account-display" value={displayName} onChange={(e) => setDisplayName(e.target.value)} />
          </Field>
        </div>
      </Modal>

      <Modal
        open={editing != null}
        destroyOnHidden
        title="编辑账号"
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => void submitEdit()}>
            保存
          </Button>
        }
      >
        <div className="space-y-4">
          {dialogError ? <Alert type="error" showIcon message={dialogError} /> : null}
          <Field label="显示名" htmlFor="account-edit-name">
            <Input id="account-edit-name" value={editName} onChange={(e) => setEditName(e.target.value)} />
          </Field>
          <Field label="重置密码" htmlFor="account-edit-password" hint="留空表示不修改；至少 8 位。">
            <Input id="account-edit-password" type="password" value={editPassword} onChange={(e) => setEditPassword(e.target.value)} />
          </Field>
          <label className="flex items-center gap-2 text-sm text-[var(--text)]">
            <input type="checkbox" checked={editAdmin} onChange={(e) => setEditAdmin(e.target.checked)} />
            平台管理员（最后一位管理员不可取消，4704）
          </label>
        </div>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        destroyOnHidden
        title="删除账号"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除「${removing?.displayName || removing?.username}」？账号将被软删并移出全部租户/团队；若为最后一位平台管理员会被拒绝（4704），不可恢复。`}
        </p>
      </Modal>
    </div>
  );
}
