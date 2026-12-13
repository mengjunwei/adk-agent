// 账号管理（FE1b 草稿·Commit 2）：工具栏搜索 + DataTable + 分页 + Tag 化 + 行操作
// （编辑：显示名/密码/平台管理员；停用/启用；删除 ConfirmDialog）。
// 契约：/api/platform/users（4.4 定稿）；AccountDto{isPlatformAdmin,disabled,createdAt}。
// 门控：menu:accounts 收口；写操作 user:manage（scope platform）。4704 最后平台
// 管理员保护——服务端消息透出。放行后替换 pages/platform/AccountsPage.tsx。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { AccountDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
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

  const columns: Column<AccountDto>[] = [
    {
      key: 'username',
      header: '用户名',
      className: 'min-w-[160px]',
      titleOf: (a) => a.username ?? undefined,
      render: (a) => <span className="cell-title">{a.username ?? '（已删除）'}</span>,
    },
    {
      key: 'displayName',
      header: '显示名',
      className: 'min-w-[140px]',
      render: (a) => <span>{a.displayName || '—'}</span>,
    },
    {
      key: 'admin',
      header: '身份',
      className: 'w-32',
      render: (a) =>
        a.isPlatformAdmin ? <Tag tone="accent">平台管理员</Tag> : <Tag tone="neutral">普通账号</Tag>,
    },
    {
      key: 'status',
      header: '状态',
      className: 'w-24 text-center',
      render: (a) =>
        a.disabled ? <Tag tone="danger">已停用</Tag> : <Tag tone="success">启用</Tag>,
    },
    {
      key: 'createdAt',
      header: '创建时间',
      className: 'w-44',
      render: (a) => <span className="cell-muted">{formatTime(a.createdAt)}</span>,
    },
    {
      key: 'actions',
      header: '操作',
      className: 'w-32 text-center',
      render: (a) => (
        <RequirePerm code="user:manage" scope="platform">
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="pencil"
              label="编辑"
              onClick={() => {
                setEditing(a);
                setEditName(a.displayName);
                setEditPassword('');
                setEditAdmin(a.isPlatformAdmin);
                setDialogError(null);
              }}
            />
            <IconBtn
              icon="power"
              label={a.disabled ? '启用' : '停用'}
              tone={a.disabled ? 'success' : 'danger'}
              onClick={() => void toggleDisabled(a)}
            />
            <IconBtn icon="trash" label="删除" tone="danger" onClick={() => setRemoving(a)} />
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
      toast.success(`账号「${name}」已创建`);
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
      toast.success('账号已更新');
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
      toast.success(a.disabled ? `「${a.displayName || a.username}」已启用` : `「${a.displayName || a.username}」已停用`);
      load();
    } catch (e: unknown) {
      // 4704 最后平台管理员不可停用——服务端消息直接透出
      toast.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteAccount(removing.id);
      toast.success(`账号「${removing.displayName || removing.username}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '删除账号失败');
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
        <ErrorBanner message={loadError} />
        <Toolbar
          left={
            <>
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索用户名或显示名…" />
              <Tag tone="accent">共 {accounts?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="user:manage" scope="platform">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建账号
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={accounts === null ? null : pager.pageRows}
          rowKey={(a) => a.id}
          empty={
            <EmptyState
              icon="user"
              title={keyword ? '没有匹配的账号' : '暂无账号'}
              hint={keyword ? '换个关键词试试' : '点击右上角「新建账号」创建第一个平台账号'}
              action={
                !keyword ? (
                  <RequirePerm code="user:manage" scope="platform">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建账号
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
        title="新建账号"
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
          <Field label="用户名" htmlFor="account-username">
            <input id="account-username" className="form-control" value={username} onChange={(e) => setUsername(e.target.value)} placeholder="登录名（全局唯一）" />
          </Field>
          <Field label="初始密码" htmlFor="account-password" hint="至少 8 位。">
            <input id="account-password" type="password" className="form-control" value={password} onChange={(e) => setPassword(e.target.value)} />
          </Field>
          <Field label="显示名" htmlFor="account-display" hint="可选；缺省与用户名一致。">
            <input id="account-display" className="form-control" value={displayName} onChange={(e) => setDisplayName(e.target.value)} />
          </Field>
        </div>
      </Modal>

      <Modal
        open={editing != null}
        title="编辑账号"
        onClose={() => setEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitEdit()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <Field label="显示名" htmlFor="account-edit-name">
            <input id="account-edit-name" className="form-control" value={editName} onChange={(e) => setEditName(e.target.value)} />
          </Field>
          <Field label="重置密码" htmlFor="account-edit-password" hint="留空表示不修改；至少 8 位。">
            <input id="account-edit-password" type="password" className="form-control" value={editPassword} onChange={(e) => setEditPassword(e.target.value)} />
          </Field>
          <label className="flex items-center gap-2 text-sm text-[var(--text)]">
            <input type="checkbox" checked={editAdmin} onChange={(e) => setEditAdmin(e.target.checked)} />
            平台管理员（最后一位管理员不可取消，4704）
          </label>
        </div>
      </Modal>

      <ConfirmDialog
        open={removing != null}
        title="删除账号"
        message={`删除「${removing?.displayName || removing?.username}」？账号将被软删并移出全部租户/团队；若为最后一位平台管理员会被拒绝（4704），不可恢复。`}
        confirmText="确认删除"
        danger
        submitting={submitting}
        onConfirm={() => void submitRemove()}
        onClose={() => setRemoving(null)}
      />
    </div>
  );
}
