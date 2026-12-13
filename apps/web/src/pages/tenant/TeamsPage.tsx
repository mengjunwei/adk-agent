// 团队管理（FE1b 草稿·Commit 2）：工具栏搜索 + DataTable + 分页 + 归档 Tag +
// IconBtn 行操作（改名/归档/恢复）+ 归档确认 ConfirmDialog + 成功 toast。
// 契约不变（/api/tenants/{tenantId}/teams）；TeamDto.archivedAt 必填化。
// 门控：menu:teams；写操作 team:manage（scope tenant）。放行后替换 TeamsPage.tsx。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { TeamDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { formatTime } from '@/utils/format';

export function TeamsPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const [teams, setTeams] = useState<TeamDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [editing, setEditing] = useState<TeamDto | null>(null);
  const [editName, setEditName] = useState('');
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

  const filtered = useMemo(() => {
    const rows = teams ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter((t) => t.name.toLowerCase().includes(k) || t.id.toLowerCase().includes(k));
  }, [teams, keyword]);

  const pager = useClientPage(filtered);

  const columns: Column<TeamDto>[] = [
    {
      key: 'name',
      header: '团队名称',
      className: 'min-w-[180px]',
      titleOf: (t) => t.name,
      render: (t) => <span className="cell-title">{t.name}</span>,
    },
    {
      key: 'status',
      header: '状态',
      className: 'w-28 text-center',
      render: (t) =>
        t.archivedAt != null ? <Tag tone="neutral">已归档</Tag> : <Tag tone="success">活跃</Tag>,
    },
    {
      key: 'createdAt',
      header: '创建时间',
      className: 'w-44',
      render: (t) => <span className="cell-muted">{formatTime(t.createdAt)}</span>,
    },
    {
      key: 'archivedAt',
      header: '归档时间',
      className: 'w-44',
      render: (t) => <span className="cell-muted">{t.archivedAt != null ? formatTime(t.archivedAt) : '—'}</span>,
    },
    {
      key: 'actions',
      header: '操作',
      className: 'w-28 text-center',
      render: (t) => (
        <RequirePerm code="team:manage" scope="tenant">
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="pencil"
              label="改名"
              onClick={() => {
                setEditing(t);
                setEditName(t.name);
                setDialogError(null);
              }}
            />
            <IconBtn
              icon="archive"
              label={t.archivedAt != null ? '恢复' : '归档'}
              tone={t.archivedAt != null ? 'success' : 'danger'}
              onClick={() => setArchiving(t)}
            />
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (!tenantId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      const created = await client.createTeam(tenantId, trimmed);
      setCreating(false);
      setName('');
      toast.success(`团队「${created.name}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建团队失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async () => {
    const trimmed = editName.trim();
    if (!tenantId || !editing || trimmed.length === 0 || trimmed === editing.name || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateTeam(tenantId, editing.id, { name: trimmed });
      setEditing(null);
      toast.success('团队已改名');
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
      toast.success(restoring ? `团队「${archiving.name}」已恢复` : `团队「${archiving.name}」已归档`);
      setArchiving(null);
      load();
    } catch (e: unknown) {
      toast.error(e instanceof Error ? e.message : '归档操作失败');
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
        <ErrorBanner message={loadError} />
        <Toolbar
          left={
            <>
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索团队名称…" />
              <Tag tone="accent">共 {teams?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <RequirePerm code="team:manage" scope="tenant">
              <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                新建团队
              </button>
            </RequirePerm>
          }
        />
        <DataTable
          columns={columns}
          rows={teams === null ? null : pager.pageRows}
          rowKey={(t) => t.id}
          empty={
            <EmptyState
              icon="users"
              title={keyword ? '没有匹配的团队' : '暂无团队'}
              hint={keyword ? '换个关键词试试' : '点击右上角「新建团队」创建第一个团队；团队成员与资源归属以团队为域'}
              action={
                !keyword ? (
                  <RequirePerm code="team:manage" scope="tenant">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建团队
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
        title="新建团队"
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
          <Field label="团队名称" htmlFor="team-name">
            <input id="team-name" className="form-control" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：平台组" />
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
          <ErrorBanner message={dialogError} />
          <Field label="新名称" htmlFor="team-rename">
            <input id="team-rename" className="form-control" value={editName} onChange={(e) => setEditName(e.target.value)} />
          </Field>
        </div>
      </Modal>

      <ConfirmDialog
        open={archiving != null}
        title={archiving?.archivedAt != null ? '恢复团队' : '归档团队'}
        message={
          archiving?.archivedAt != null
            ? `恢复「${archiving?.name}」后团队成员可继续使用。`
            : `归档「${archiving?.name}」后该团队资源只读、成员不再可进入；恢复可随时操作。`
        }
        confirmText={archiving?.archivedAt != null ? '确认恢复' : '确认归档'}
        danger={archiving?.archivedAt == null}
        submitting={submitting}
        onConfirm={() => void submitArchive()}
        onClose={() => setArchiving(null)}
      />
    </div>
  );
}
