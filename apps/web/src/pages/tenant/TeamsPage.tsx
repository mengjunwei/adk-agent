// 团队管理（A1 Task 5.2 / spec §7）：租户域——列表 + 创建 + 改名 + 归档。
// 门控：路由由 menu:teams 收口；页内写操作按 team:manage（scope tenant）。
// TODO（后端 Task 4.4 落地后自动通）：/api/tenants/{tenantId}/teams 端点尚未进 main
// ——client 按计划 §5.2 形状先行，真机 404 时错误条可读呈现。
import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { TeamDto } from '@/api/types/org';
import { RequirePerm } from '@/auth/RequirePerm';
import { AppPagination, useClientPaging } from '@/components/AppPagination';
import { toast } from '@/components/toast';
import { ErrorBanner, Field, ListPlaceholder, Modal } from '@/components/ui';

export function TeamsPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const [teams, setTeams] = useState<TeamDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const { paged, page, pageSize, onPageChange } = useClientPaging(teams ?? []);
  // 行内改名 / 归档确认弹窗共用一个目标团队
  const [editing, setEditing] = useState<TeamDto | null>(null);
  const [editName, setEditName] = useState('');
  const [editError, setEditError] = useState<string | null>(null);
  const [archiving, setArchiving] = useState<TeamDto | null>(null);

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listTeams(tenantId)
      .then((rows) => {
        setLoadError(null);
        setTeams(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '团队列表加载失败');
        setTeams([]);
      });
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (!tenantId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await client.createTeam(tenantId, trimmed);
      setCreating(false);
      setName('');
      toast.success('团队已创建');
      load();
    } catch (e: unknown) {
      setSubmitError(e instanceof Error ? e.message : '创建团队失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async () => {
    const trimmed = editName.trim();
    if (!tenantId || !editing || trimmed.length === 0 || trimmed === editing.name || submitting) return;
    setSubmitting(true);
    setEditError(null);
    try {
      await client.updateTeam(tenantId, editing.id, { name: trimmed });
      setEditing(null);
      toast.success('团队已改名');
      load();
    } catch (e: unknown) {
      setEditError(e instanceof Error ? e.message : '改名失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitArchive = async () => {
    if (!tenantId || !archiving || submitting) return;
    setSubmitting(true);
    setEditError(null);
    try {
      const target = archiving;
      await client.updateTeam(tenantId, target.id, { archived: target.archivedAt == null });
      setArchiving(null);
      toast.success(target.archivedAt == null ? '团队已归档' : '团队已恢复');
      load();
    } catch (e: unknown) {
      setEditError(e instanceof Error ? e.message : '归档操作失败，请稍后重试');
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

      <main className="flex-1 px-6 py-5">
        <div className="mx-auto max-w-3xl space-y-4">
          <ErrorBanner message={loadError ?? editError} />
          <div className="flex items-center justify-between">
            <p className="text-sm text-[var(--muted)]">当前租户的全部团队；团队成员与资源归属以团队为域。</p>
            <RequirePerm code="team:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建团队
              </button>
            </RequirePerm>
          </div>

          <div className="rounded-[var(--radius-lg)] border border-[var(--border)] bg-[var(--card)] [box-shadow:var(--shadow-sm),var(--edge-hi)]">
            <ListPlaceholder loading={teams === null} empty={teams?.length === 0} emptyText="暂无团队" />
            {teams != null && teams.length > 0 ? (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-[var(--border)] text-left text-[var(--muted)]">
                    <th className="px-4 py-2.5 font-medium">名称</th>
                    <th className="px-4 py-2.5 font-medium">状态</th>
                    <th className="px-4 py-2.5 font-medium">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {paged.map((t) => (
                    <tr key={t.id} className="border-b border-[var(--border)] last:border-b-0">
                      <td className="px-4 py-2.5 text-[var(--text)]">{t.name}</td>
                      <td className="px-4 py-2.5 text-[var(--muted)]">
                        {t.archivedAt != null ? '已归档' : '活跃'}
                      </td>
                      <td className="px-4 py-2.5">
                        <RequirePerm code="team:manage" scope="tenant">
                          <span className="flex gap-3">
                            <button
                              type="button"
                              className="cursor-pointer text-[var(--accent)] hover:underline"
                              onClick={() => {
                                setEditing(t);
                                setEditName(t.name);
                                setEditError(null);
                              }}
                            >
                              改名
                            </button>
                            <button
                              type="button"
                              className="cursor-pointer text-[var(--muted-light)] hover:underline"
                              onClick={() => setArchiving(t)}
                            >
                              {t.archivedAt != null ? '恢复' : '归档'}
                            </button>
                          </span>
                        </RequirePerm>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {/* 分页（v2 第四节：恒渲染——空数据也显示，pageSizes 固定，pageSize 变更回第 1 页） */}
            <AppPagination page={page} pageSize={pageSize} total={teams?.length ?? 0} onPageChange={onPageChange} />

          </div>
        </div>
      </main>

      <Modal
        open={creating}
        title="新建团队"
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
          <Field label="团队名称" htmlFor="team-name">
            <input
              id="team-name"
              className="form-control"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="例如：平台组"
            />
          </Field>
        </div>
      </Modal>

      <Modal
        open={editing != null}
        title="团队改名"
        onClose={() => setEditing(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitRename()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={submitError} />
          <Field label="新名称" htmlFor="team-rename">
            <input
              id="team-rename"
              className="form-control"
              value={editName}
              onChange={(e) => setEditName(e.target.value)}
            />
          </Field>
        </div>
      </Modal>

      <Modal
        open={archiving != null}
        title={archiving?.archivedAt != null ? '恢复团队' : '归档团队'}
        onClose={() => setArchiving(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitArchive()}>
            确认
          </button>
        }
      >
        <p className="text-sm text-[var(--text)]">
          {archiving?.archivedAt != null
            ? `恢复「${archiving.name}」后团队成员可继续使用。`
            : `归档「${archiving?.name}」后该团队资源只读、成员不再可进入。`}
        </p>
      </Modal>
    </div>
  );
}
