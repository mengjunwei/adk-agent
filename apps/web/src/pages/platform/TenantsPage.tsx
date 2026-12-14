// 租户管理（FE1b Commit 2·六页模板范式）：工具栏搜索 + DataTable + 分页 +
// EmptyState + 创建成功 toast。按端点能力如实不做行操作（4.4 无租户
// 改名/停用/删除端点——不造假交互，租户管理增强随下一 Phase 后端补端点跟进）。
// 六页统一范式：Toolbar → DataTable → Pagination → Modal 表单。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { TenantDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { toast } from '@/components/ui-feedback';
import { formatTime } from '@/utils/format';

export function TenantsPage() {
  const client = useApi();
  const [tenants, setTenants] = useState<TenantDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // 创建弹窗状态（同现状：name + submitting + submitError）
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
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

  const columns: Column<TenantDto>[] = [
    {
      key: 'name',
      header: '租户名称',
      className: 'min-w-[200px]',
      titleOf: (t) => t.name,
      render: (t) => <span className="cell-title">{t.name}</span>,
    },
    {
      key: 'id',
      header: 'ID',
      className: 'min-w-[180px]',
      titleOf: (t) => t.id,
      render: (t) => <span className="cell-muted">{t.id}</span>,
    },
    {
      key: 'createdAt',
      header: '创建时间',
      className: 'w-44',
      render: (t) => <span className="cell-muted">{formatTime(t.createdAt)}</span>,
    },
  ];

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createTenant({ name: trimmed });
      setCreating(false);
      setName('');
      toast.success(`租户「${trimmed}」已创建`);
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
        <ErrorBanner message={loadError} />
        <Toolbar
          left={
            <>
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索租户名称或 ID…" />
              <Tag tone="accent">
                共 {tenants?.length ?? 0} 个
              </Tag>
            </>
          }
          right={
            <RequirePerm code="tenant:manage" scope="platform">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建租户
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={tenants === null ? null : pager.pageRows}
          rowKey={(t) => t.id}
          empty={
            <EmptyState
              icon="building"
              title={keyword ? '没有匹配的租户' : '暂无租户'}
              hint={
                keyword
                  ? '换个关键词试试，支持名称与 ID 模糊匹配'
                  : '平台还没有任何租户；点击右上角「新建租户」创建第一个隔离域'
              }
              action={
                !keyword ? (
                  <RequirePerm code="tenant:manage" scope="platform">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建租户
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
        title="新建租户"
        onClose={() => {
          setCreating(false);
          setSubmitError(null);
        }}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitCreate()}>
            {submitting ? '创建中…' : '创建'}
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <Field
            label="租户名称"
            htmlFor="tenant-name"
            hint="创建即在事务内播种内置角色与默认团队。"
          >
            <input
              id="tenant-name"
              className="form-control"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="例如：研发中心"
            />
          </Field>
        </div>
      </Modal>
      {/* IconBtn 本页未用（无行操作）；其余五页操作列范式：
          <div className="flex justify-center gap-1">
            <IconBtn icon="pencil" label="改名" onClick={() => …} />
            <IconBtn icon="trash" label="删除" tone="danger" onClick={() => …} />
          </div>
          危险操作经 ConfirmDialog（后果文案）后再提交。 */}
    </div>
  );
}
