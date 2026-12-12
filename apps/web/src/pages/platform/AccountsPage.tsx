// 账号管理（A1 Task 5.2 / spec §7）：平台域——列表 + 创建。
// 门控：路由由 menu:accounts 收口；页内写操作按 user:manage（scope platform）。
// TODO（后端 Task 4.1/4.4 落地后补齐）：停用/启用、重置密码、设为/取消平台管理员
// 依赖 PATCH /api/platform/users/{id}（client.updateAccount 已就位）——现端点不存在，
// 本轮不渲染对应操作按钮，端点上线后同轮对接。
import { useCallback, useEffect, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { AccountDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

export function AccountsPage() {
  const client = useApi();
  const [accounts, setAccounts] = useState<AccountDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const { paged, page, pageSize, onPageChange } = useClientPaging(accounts ?? []);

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

  const submitCreate = async () => {
    const name = username.trim();
    if (name.length === 0 || password.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createAccount({ username: name, password, displayName: displayName.trim() || undefined });
      toast.success('账号已创建');
      setCreating(false);
      setUsername('');
      setPassword('');
      setDisplayName('');
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '创建账号失败，请稍后重试');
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

      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-3xl space-y-4">
          <ErrorBanner message={loadError} />
          <div className="flex items-center justify-between">
            <p className="text-sm text-[var(--muted)]">
              平台账号列表；创建账号即加入本租户（挂基础角色「租户成员」）。
            </p>
            <RequirePerm code="user:manage" scope="platform">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建账号
              </button>
            </RequirePerm>
          </div>

          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <ListPlaceholder loading={accounts === null} empty={accounts?.length === 0} emptyText="暂无账号" />
            {accounts != null && accounts.length > 0 ? (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-[var(--border)] text-left text-[var(--muted)]">
                    <th className="px-4 py-2.5 font-medium">用户名</th>
                    <th className="px-4 py-2.5 font-medium">显示名</th>
                    <th className="px-4 py-2.5 font-medium">平台管理员</th>
                  </tr>
                </thead>
                <tbody>
                  {paged.map((a) => (
                    <tr key={a.id} className="border-b border-[var(--border)] last:border-b-0">
                      <td className="px-4 py-2.5 text-[var(--text)]">{a.username ?? '（已删除）'}</td>
                      <td className="px-4 py-2.5 text-[var(--text)]">{a.displayName || '—'}</td>
                      <td className="px-4 py-2.5 text-[var(--muted)]">{a.isAdmin ? '是' : '否'}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {/* 分页（v2 第四节：恒渲染——空数据也显示，pageSizes 固定，pageSize 变更回第 1 页） */}
            <AppPagination page={page} pageSize={pageSize} total={accounts?.length ?? 0} onPageChange={onPageChange} />

          </div>
        </div>
      </main>

      <Modal
        open={creating}
        title="新建账号"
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
          <Field label="用户名" htmlFor="account-username">
            <input
              id="account-username"
              className="form-control"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              placeholder="登录名（全局唯一）"
            />
          </Field>
          <Field label="初始密码" htmlFor="account-password">
            <input
              id="account-password"
              type="password"
              className="form-control"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="必填"
            />
          </Field>
          <Field label="显示名" htmlFor="account-display" hint="可选；缺省与用户名一致。">
            <input
              id="account-display"
              className="form-control"
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
            />
          </Field>
        </div>
      </Modal>
    </div>
  );
}
