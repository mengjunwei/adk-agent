// 团队管理（FE1b→批5-1 antd 换装）：工具栏搜索 + Table + 分页 + 归档 Tag +
// 行操作（改名/归档/恢复）+ 归档确认 antd Modal + 成功 message。
// 契约不变（/api/tenants/{tenantId}/teams）；TeamDto.archivedAt 必填化。
// 门控：menu:teams；写操作 team:manage（scope tenant）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { TeamDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function TeamsPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { me } = useMe();
  // 租户列三档显隐（me 投影双旗标口径；定域页行同租户——显式体现行内归宿）
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const tenantNameOf = (id: string | null) =>
    id ? me?.tenants.find((t) => t.id === id)?.name ?? me?.teams.find((tm) => tm.tenantId === id)?.tenantName ?? '—' : '—';
  const [teams, setTeams] = useState<TeamDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // W-NEW-08：含归档开关（QA 走查页间不一致——ProjectsPage 同款）
  const [showArchived, setShowArchived] = useState(false);
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{ name: string }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<TeamDto | null>(null);
  const [renameForm] = Form.useForm<{ name: string }>();
  const [archiving, setArchiving] = useState<TeamDto | null>(null);

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listTeams(tenantId, { includeArchived: showArchived })
      .then((rows) => {
        setLoadError(null);
        setTeams(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '团队列表加载失败');
        setTeams([]);
      });
  }, [client, tenantId, showArchived]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = teams ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter((t) => t.name.toLowerCase().includes(k) || t.id.toLowerCase().includes(k));
  }, [teams, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<TeamDto> = [
    {
      title: '团队名称',
      dataIndex: 'name',
      ellipsis: true,
      render: (_, t) => <span className="cell-title">{t.name}</span>,
    },
    // 租户列（E 件定域页归宿显式化）——三档数据驱动（行同租户，multiTenant 才显）
    ...(multiTenant
      ? [
          {
            title: '租户',
            dataIndex: 'tenantId',
            width: 150,
            ellipsis: true,
            render: (_, t) => <span className="text-xs">{tenantNameOf(t.tenantId)}</span>,
          } as ColumnsType<TeamDto>[number],
        ]
      : []),
    {
      title: '状态',
      dataIndex: 'archivedAt',
      width: 112,
      align: 'center',
      render: (_, t) =>
        t.archivedAt != null ? <Tag>已归档</Tag> : <Tag color="success">活跃</Tag>,
    },
    {
      title: '创建时间',
      dataIndex: 'createdAt',
      width: 176,
      render: (_, t) => <span className="cell-muted">{formatTime(t.createdAt)}</span>,
    },
    {
      title: '归档时间',
      dataIndex: 'archivedAt',
      width: 176,
      render: (_, t) => <span className="cell-muted">{t.archivedAt != null ? formatTime(t.archivedAt) : '—'}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 112,
      align: 'center',
      render: (_, t) => (
        <RequirePerm code="team:manage" scope="tenant">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title="改名"
              aria-label="改名"
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setEditing(t);
                setDialogError(null);
              }}
            />
            <Button
              type="text"
              size="small"
              danger={t.archivedAt == null}
              title={t.archivedAt != null ? '恢复' : '归档'}
              aria-label={t.archivedAt != null ? '恢复' : '归档'}
              icon={<Icon name="archive" size={15} />}
              onClick={() => setArchiving(t)}
            />
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async (values: { name: string }) => {
    const trimmed = values.name.trim();
    if (!tenantId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      const created = await client.createTeam(tenantId, trimmed);
      setCreating(false);
      createForm.resetFields();
      msg.success(`团队「${created.name}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建团队失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async (values: { name: string }) => {
    const trimmed = values.name.trim();
    if (!tenantId || !editing || trimmed.length === 0 || trimmed === editing.name || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateTeam(tenantId, editing.id, { name: trimmed });
      setEditing(null);
      msg.success('团队已改名');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '改名失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitArchive = async () => {
    if (!tenantId || !archiving || submitting) return;
    setSubmitting(true);
    const restoring = archiving.archivedAt != null;
    try {
      await client.updateTeam(tenantId, archiving.id, { archived: !restoring });
      msg.success(restoring ? `团队「${archiving.name}」已恢复` : `团队「${archiving.name}」已归档`);
      setArchiving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '归档操作失败');
      setArchiving(null);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>团队管理</h2>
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
                placeholder="搜索团队名称…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {teams?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <>
              <Checkbox
                checked={showArchived}
                onChange={(e) => {
                  setShowArchived(e.target.checked);
                  pager.reset();
                }}
              >
                含已归档
              </Checkbox>
              <RequirePerm code="team:manage" scope="tenant">
                <Button type="primary" onClick={() => setCreating(true)}>
                  新建团队
                </Button>
              </RequirePerm>
            </>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={teams === null ? undefined : pager.pageRows}
            rowKey="id"
            loading={teams === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="users"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的团队' : '暂无团队'}
                  hint={keyword ? '换个关键词或调整筛选条件试试' : '点击右上角「新建团队」创建第一个团队；团队成员与资源归属以团队为域'}
                  action={
                    !keyword ? (
                      <RequirePerm code="team:manage" scope="tenant">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建团队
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
        title="新建团队"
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
          <Form.Item label="团队名称" name="name" rules={[{ required: true, whitespace: true, message: '团队名称必填' }]}>
            <Input placeholder="例如：平台组" />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={editing != null}
        destroyOnHidden
        title="团队改名"
        onCancel={() => setEditing(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => renameForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={renameForm} layout="vertical" onFinish={submitRename}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="新名称" name="name" initialValue={editing?.name} rules={[{ required: true, whitespace: true, message: '名称必填' }]}>
            <Input />
          </Form.Item>
        </Form>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={archiving != null}
        destroyOnHidden
        title={archiving?.archivedAt != null ? '恢复团队' : '归档团队'}
        okText={archiving?.archivedAt != null ? '确认恢复' : '确认归档'}
        cancelText="取消"
        okButtonProps={{ danger: archiving?.archivedAt == null }}
        confirmLoading={submitting}
        onOk={() => void submitArchive()}
        onCancel={() => setArchiving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {archiving?.archivedAt != null
            ? `恢复「${archiving?.name}」后团队成员可继续使用。`
            : `归档「${archiving?.name}」后该团队资源只读、成员不再可进入；恢复可随时操作。`}
        </p>
      </Modal>
    </div>
  );
}
