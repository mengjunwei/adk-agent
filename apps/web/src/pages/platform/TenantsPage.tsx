// 租户管理（A1 Task 5.2 / spec §7）：平台域——列表 + 创建。
// 门控：路由由 menu:tenants 收口；页内写操作按 tenant:manage（scope platform）。
// 契约出入：main 现状端点 GET/POST /api/tenants 的 body 仅 {name}（首个管理员由
// 成员端点指派）——计划 §5.2 的 adminUsername/adminPassword 形状待后端 Task 4.4。
import { useCallback, useEffect, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { TenantDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

export function TenantsPage() {
  const client = useApi();
  const [tenants, setTenants] = useState<TenantDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const { paged, page, pageSize, onPageChange } = useClientPaging(tenants ?? []);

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

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createTenant(trimmed);
      setCreating(false);
      setName('');
      toast.success('租户已创建');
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

      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-3xl space-y-4">
          <ErrorBanner message={loadError} />
          <div className="flex items-center justify-between">
            <p className="text-sm text-[var(--muted)]">平台全部租户；创建后内置角色与默认团队自动播种。</p>
            <RequirePerm code="tenant:manage" scope="platform">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建租户
              </button>
            </RequirePerm>
          </div>

          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <ListPlaceholder loading={tenants === null} empty={tenants?.length === 0} emptyText="暂无租户" />
            {tenants != null && tenants.length > 0 ? (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-[var(--border)] text-left text-[var(--muted)]">
                    <th className="px-4 py-2.5 font-medium">名称</th>
                    <th className="px-4 py-2.5 font-medium">ID</th>
                  </tr>
                </thead>
                <tbody>
                  {paged.map((t) => (
                    <tr key={t.id} className="border-b border-[var(--border)] last:border-b-0">
                      <td className="px-4 py-2.5 text-[var(--text)]">{t.name}</td>
                      <td className="px-4 py-2.5 font-mono text-xs text-[var(--muted)]">{t.id}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {/* 分页（v2 第四节：恒渲染——空数据也显示，pageSizes 固定，pageSize 变更回第 1 页） */}
            <AppPagination page={page} pageSize={pageSize} total={tenants?.length ?? 0} onPageChange={onPageChange} />
          </div>
        </div>
      </main>

      <Modal
        open={creating}
        title="新建租户"
        onClose={() => {
          setCreating(false);
          setSubmitError(null);
        }}
        footer={
          <>
            <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitCreate()}>
              {submitting ? '创建中…' : '创建'}
            </button>
          </>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <Field label="租户名称" htmlFor="tenant-name" hint="创建即在事务内播种内置角色与默认团队。">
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
    </div>
  );
}
