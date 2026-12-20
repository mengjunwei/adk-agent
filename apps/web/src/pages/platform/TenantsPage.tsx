// 租户管理（FE1b→批5-1 antd 换装→租户管理扩展批→8b35c60 契约补齐接入→批③缺陷
// 配套守卫）：工具栏搜索 + Table + 分页 + 创建/改名/停用恢复/删除行操作（PATCH
// name/enabled + DELETE 软删）。状态三态=已删除（archivedAt 非空，软删行保留可
// 审计——恢复 V1 无端点，已删行操作钮隐藏）/ 停用（status 0）/ 启用（status 1）。
// 内置 default 租户（保护锚=租户名）三写入口前端同拒：改名/停用置灰、软删确认
// 拦截；恢复不在拒面；服务端 4706/4707 兜底拒绝时 message 原样透出。
// 页面范式：Toolbar → Table（antd）→ Pagination（antd）→ Modal 表单（antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Form, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { TenantDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function TenantsPage() {
  const client = useApi();
  const [tenants, setTenants] = useState<TenantDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // 创建弹窗状态（Form 接管字段：name → Form.Item；submitError/submitting 留页面态）
  const [creating, setCreating] = useState(false);
  const [form] = Form.useForm<{ name: string }>();
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  // 行操作（租户管理扩展批）：改名弹窗 + 软删确认
  const [renaming, setRenaming] = useState<TenantDto | null>(null);
  const [renameForm] = Form.useForm<{ name: string }>();
  const [renamingBusy, setRenamingBusy] = useState(false);
  const [renameError, setRenameError] = useState<string | null>(null);
  const [removing, setRemoving] = useState<TenantDto | null>(null);
  // 删除在途行锚（按行隔离，不全局锁；D 件 SessionsPage 同形缺陷同笔修法）：
  // confirmLoading 只对被删行生效；busy 清除收口 finally（成功/失败/超时三路都清）
  const [removingBusyId, setRemovingBusyId] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);

  const load = useCallback(() => {
    void client
      .listTenants()
      .then((rows) => {
        setLoadError(null);
        setTenants(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '租户列表加载失败');
        setTenants([]);
      });
  }, [client]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = tenants ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (t) => t.name.toLowerCase().includes(k) || t.id.toLowerCase().includes(k),
    );
  }, [tenants, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<TenantDto> = [
    {
      title: '状态',
      width: 90,
      align: 'center',
      key: 'status',
      render: (_, t) => {
        // 三态：已删除（软删行保留可审计——恢复 V1 无端点）/ 停用 / 启用
        if (t.archivedAt != null) return <Tag color="error">已删除</Tag>;
        return t.status === 0 ? <Tag>停用</Tag> : <Tag color="success">启用</Tag>;
      },
    },
    {
      title: '租户名称',
      dataIndex: 'name',
      ellipsis: true,
      render: (_, t) => <span className="cell-title">{t.name}</span>,
    },
    {
      title: 'ID',
      dataIndex: 'id',
      ellipsis: true,
      render: (_, t) => <span className="cell-muted">{t.id}</span>,
    },
    {
      title: '创建时间',
      dataIndex: 'createdAt',
      width: 176,
      render: (_, t) => <span className="cell-muted">{formatTime(t.createdAt)}</span>,
    },
    {
      title: '操作',
      width: 130,
      align: 'center',
      key: 'actions',
      render: (_, t) => {
        // 已删行（软删保留可审计）：恢复 V1 无端点——操作钮整体隐藏
        if (t.archivedAt != null) return null;
        const active = t.status !== 0;
        // 内置 default 租户保护锚（服务端 authz::BUILTIN_TENANT_NAME）：三个写入口
        // 前端同拒——改名/停用钮置灰、软删 confirm 入口拦截（不弹窗）；恢复
        // （enabled:true）不在拒面。服务端 4706 兜底拒绝时 message 原样透出。
        const isBuiltinDefault = t.name === 'default';
        return (
          <RequirePerm code="tenant:manage" scope="platform">
            <div className="flex items-center justify-center gap-1">
              <Button
                type="link"
                size="small"
                data-testid={`tenant-rename-${t.id}`}
                disabled={isBuiltinDefault}
                onClick={() => {
                  setRenaming(t);
                  setRenameError(null);
                  renameForm.setFieldsValue({ name: t.name });
                }}
              >
                改名
              </Button>
              <Button
                type="link"
                size="small"
                disabled={isBuiltinDefault && active}
                loading={togglingId === t.id}
                onClick={() => void toggleStatus(t)}
              >
                {active ? '停用' : '恢复'}
              </Button>
              <Button
                type="link"
                danger
                size="small"
                disabled={isBuiltinDefault}
                onClick={() => setRemoving(t)}
              >
                删除
              </Button>
            </div>
          </RequirePerm>
        );
      },
    },
  ];

  const submitCreate = async (values: { name: string }) => {
    const trimmed = values.name.trim();
    if (trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createTenant({ name: trimmed });
      setCreating(false);
      form.resetFields();
      msg.success(`租户「${trimmed}」已创建`);
      load();
    } catch (e: unknown) {
      // 保护规则 / 参数错误信封（4701-4705 / 1001）服务端消息面向用户，直接透出
      setSubmitError(e instanceof Error ? e.message : '创建租户失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async (vals: { name: string }) => {
    if (!renaming) return;
    const trimmed = (vals.name ?? '').trim();
    if (trimmed.length === 0 || renamingBusy) return;
    setRenamingBusy(true);
    setRenameError(null);
    try {
      await client.patchTenant(renaming.id, { name: trimmed });
      msg.success(`租户「${trimmed}」已改名`);
      setRenaming(null);
      load();
    } catch (e: unknown) {
      // 同名唯一校验（4001 域）服务端消息透出
      setRenameError(e instanceof Error ? e.message : '改名失败，请稍后重试');
    } finally {
      setRenamingBusy(false);
    }
  };

  // 停用/恢复（8b35c60 契约接入：PATCH {enabled}——status 回显数据驱动钮态）
  const toggleStatus = async (t: TenantDto) => {
    if (togglingId) return;
    setTogglingId(t.id);
    const enable = t.status === 0;
    try {
      await client.patchTenant(t.id, { enabled: enable });
      msg.success(`租户「${t.name}」已${enable ? '恢复启用' : '停用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '操作失败');
    } finally {
      setTogglingId(null);
    }
  };

  const confirmRemove = async () => {
    if (!removing) return;
    setRemovingBusyId(removing.id);
    try {
      await client.deleteTenant(removing.id);
      msg.success(`租户「${removing.name}」已删除（软删，数据保留可审计）`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除租户失败');
    } finally {
      setRemovingBusyId(null);
    }
  };

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>租户管理</h2>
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
                placeholder="搜索租户名称或 ID…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {tenants?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="tenant:manage" scope="platform">
              <Button type="primary" onClick={() => setCreating(true)}>
                新建租户
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={tenants === null ? undefined : pager.pageRows}
            rowKey="id"
            loading={tenants === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="building"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的租户' : '暂无租户'}
                  hint={keyword ? '换个关键词或调整筛选条件试试' : '平台还没有任何租户；点击右上角「新建租户」创建第一个隔离域'}
                  action={
                    !keyword ? (
                      <RequirePerm code="tenant:manage" scope="platform">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建租户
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
        title="新建租户"
        onCancel={() => {
          setCreating(false);
          setSubmitError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => form.submit()}>
            创建
          </Button>
        }
      >
        <Form form={form} layout="vertical" onFinish={submitCreate}>
          {submitError ? <Alert type="error" showIcon message={submitError} className="!mb-3" /> : null}
          <Form.Item
            label="租户名称"
            name="name"
            rules={[{ required: true, whitespace: true, message: '租户名称必填' }]}
            extra="创建即在事务内播种内置角色与默认团队。"
          >
            <Input placeholder="例如：研发中心" />
          </Form.Item>
        </Form>
      </Modal>
      {/* 改名弹窗（预填当前名；同名唯一校验服务端透出） */}
      <Modal
        open={renaming != null}
        title={`租户改名 — ${renaming?.name ?? ''}`}
        destroyOnHidden
        onCancel={() => {
          setRenaming(null);
          setRenameError(null);
        }}
        footer={
          <Button type="primary" loading={renamingBusy} onClick={() => renameForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={renameForm} layout="vertical" onFinish={submitRename}>
          {renameError ? <Alert type="error" showIcon message={renameError} className="!mb-3" /> : null}
          <Form.Item
            label="租户名称"
            name="name"
            rules={[{ required: true, whitespace: true, message: '租户名称必填' }]}
            extra="改名不影响租户下团队与成员关系。"
          >
            <Input placeholder="例如：研发中心" />
          </Form.Item>
        </Form>
      </Modal>

      {/* 软删确认（archived_at 置当前——恢复 V1 无端点，警示明确；confirmLoading
          按行锚定 removingBusyId，陈旧 busy 不锁下一行确认钮） */}
      <Modal
        open={removing != null}
        title="删除租户"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={removingBusyId === (removing?.id ?? null)}
        onOk={() => void confirmRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除租户「${removing?.name}」？软删保留数据可审计（关联团队、会话一并停用视图）；
          当前版本不支持恢复，删除前请确认。`}
        </p>
      </Modal>

      {/* 行操作列范式（后续页）：antd Button type="text" + icon + title（原 IconBtn 语义），
          危险操作经 Modal confirm（danger okButtonProps）后再提交。 */}
    </div>
  );
}
