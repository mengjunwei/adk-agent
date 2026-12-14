// 租户管理（FE1b→批5-1 antd 换装）：工具栏搜索 + Table + 分页 + Empty + 创建
// 成功 message。按端点能力如实不做行操作（4.4 无租户改名/停用/删除端点——不造假
// 交互，租户管理增强随下一 Phase 后端补端点跟进）。
// 页面范式：Toolbar → Table（antd）→ Pagination（antd）→ Modal 表单（antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Empty, Form, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { TenantDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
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
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的租户' : '暂无租户'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword
                          ? '换个关键词试试，支持名称与 ID 模糊匹配'
                          : '平台还没有任何租户；点击右上角「新建租户」创建第一个隔离域'}
                      </div>
                    </>
                  }
                >
                  {!keyword ? (
                    <RequirePerm code="tenant:manage" scope="platform">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建租户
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
      {/* 行操作列范式（后续页）：antd Button type="text" + icon + title（原 IconBtn 语义），
          危险操作经 Modal confirm（danger okButtonProps）后再提交。 */}
    </div>
  );
}
