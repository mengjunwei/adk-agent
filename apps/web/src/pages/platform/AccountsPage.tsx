// 账号管理（FE1b→批5-1 antd 换装）：工具栏搜索 + Table + 分页 + Tag 化 + 行操作
// （编辑：显示名/密码/平台管理员；停用/启用；删除 antd Modal 危险确认）。
// 契约：/api/platform/users（4.4 定稿）；AccountDto{isPlatformAdmin,disabled,createdAt}。
// 门控：menu:accounts 收口；写操作 user:manage（scope platform）。4704 最后平台
// 管理员保护——服务端消息透出。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { AccountDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function AccountsPage() {
  const client = useApi();
  const [accounts, setAccounts] = useState<AccountDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{ username: string; password: string; displayName?: string }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<AccountDto | null>(null);
  const [editForm] = Form.useForm<{ editName?: string; editPassword?: string }>();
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
      // 租户归属摘要（E 件归属标注⑤：团队成员派生 ∪ 创建者锚租户）——平台域页
      // 恒显（归属列即本页核心新增；无 me 三档语境——平台视角全量可见）。
      // 形态照 E 清单口径：单租户显名称、多租户显计数（title 悬浮全量名）。
      title: '归属租户',
      key: 'tenants',
      ellipsis: true,
      render: (_, a) => {
        const list = a.tenants ?? [];
        if (list.length === 0) return <span className="cell-muted">—</span>;
        const names = list.map((t) => t.name).join('、');
        return (
          <span className="text-xs" title={names}>
            {list.length === 1 ? names : `${list.length} 个租户`}
          </span>
        );
      },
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

  const submitCreate = async (values: { username: string; password: string; displayName?: string }) => {
    const name = values.username.trim();
    const password = values.password;
    if (name.length === 0 || password.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createAccount({ username: name, password, displayName: (values.displayName ?? '').trim() || undefined });
      setCreating(false);
      createForm.resetFields();
      msg.success(`账号「${name}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建账号失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitEdit = async (values: { editName?: string; editPassword?: string }) => {
    if (!editing || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateAccount(editing.id, {
        displayName: (values.editName ?? '').trim() || undefined,
        password: (values.editPassword ?? '').length > 0 ? values.editPassword : undefined,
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
                <EmptyState
                  icon="user"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的账号' : '暂无账号'}
                  hint={keyword ? '换个关键词或调整筛选条件试试' : '点击右上角「新建账号」创建第一个平台账号'}
                  action={
                    !keyword ? (
                      <RequirePerm code="user:manage" scope="platform">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建账号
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
        open={creating}
        destroyOnHidden
        title="新建账号"
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => createForm.submit()}>
            创建
          </Button>
        }
      >
        <Form form={createForm} layout="vertical" onFinish={submitCreate}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="用户名" name="username" rules={[{ required: true, whitespace: true, message: '用户名必填' }]}>
            <Input placeholder="登录名（全局唯一）" />
          </Form.Item>
          <Form.Item label="初始密码" name="password" rules={[{ required: true, message: '初始密码必填' }]} extra="至少 8 位。">
            <Input type="password" />
          </Form.Item>
          <Form.Item label="显示名" name="displayName" extra="可选；缺省与用户名一致。">
            <Input />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={editing != null}
        destroyOnHidden
        title="编辑账号"
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => editForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={editForm} layout="vertical" onFinish={submitEdit}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="显示名" name="editName" initialValue={editing?.displayName}>
            <Input />
          </Form.Item>
          <Form.Item label="重置密码" name="editPassword" extra="留空表示不修改；至少 8 位。">
            <Input type="password" />
          </Form.Item>
          <Checkbox checked={editAdmin} onChange={(e) => setEditAdmin(e.target.checked)}>
            平台管理员（最后一位管理员不可取消，4704）
          </Checkbox>
        </Form>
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
