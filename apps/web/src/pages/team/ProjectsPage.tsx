// 项目管理（FE3 · 团队域第九页）：列表（未归档默认 + 归档查看开关）/新建/改名/
// 归档（软删 ConfirmDialog）。默认项目保护 = 服务端 1001 文案透出（前端不做名字判断）。
// 隔离口径同 FE2/FE3 全域（teamId 锚 = currentTeam；无团队空态不发请求）。
// 门控：project:read / project:manage。恢复端点后端 V1 未提供——如实不做恢复操作。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { useApi } from '@/api/context';
import type { ProjectDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { ErrorBanner, Field, Modal } from '@/components/ui';
import { DataTable, EmptyState, IconBtn, Pagination, SearchInput, Tag, Toolbar, useClientPage, type Column } from '@/components/ui-data';
import { ConfirmDialog, toast } from '@/components/ui-feedback';
import { formatTime } from '@/utils/format';

export function ProjectsPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  const teamId = me?.teams.find((t) => t.id === currentTeam?.id)?.id ?? currentTeam?.id ?? null;

  const [projects, setProjects] = useState<ProjectDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [showArchived, setShowArchived] = useState(false);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [renaming, setRenaming] = useState<ProjectDto | null>(null);
  const [renameTo, setRenameTo] = useState('');
  const [archiving, setArchiving] = useState<ProjectDto | null>(null);

  const load = useCallback(() => {
    if (!teamId) return;
    void client
      .listProjects(teamId, { includeArchived: showArchived })
      .then((rows) => {
        setLoadError(null);
        setProjects(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '项目清单加载失败');
        setProjects([]);
      });
  }, [client, teamId, showArchived]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = projects ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (p) =>
        p.name.toLowerCase().includes(k) ||
        (p.description ?? '').toLowerCase().includes(k),
    );
  }, [projects, keyword]);

  const pager = useClientPage(filtered);

  const columns: Column<ProjectDto>[] = [
    {
      key: 'name',
      header: '项目',
      className: 'min-w-[200px]',
      titleOf: (p) => p.name,
      render: (p) => (
        <span className="cell-title">
          {p.name}
          {p.archivedAt != null ? <span className="ml-2 align-middle"><Tag tone="neutral">已归档</Tag></span> : null}
        </span>
      ),
    },
    {
      key: 'description',
      header: '描述',
      className: 'min-w-[220px]',
      titleOf: (p) => p.description ?? undefined,
      render: (p) => <span className="truncate text-[13px] text-[var(--muted)]">{p.description ?? '—'}</span>,
    },
    {
      key: 'createdAt',
      header: '创建时间',
      className: 'w-44',
      render: (p) => <span className="cell-muted">{formatTime(p.createdAt)}</span>,
    },
    {
      key: 'actions',
      header: '操作',
      className: 'w-32 text-center',
      render: (p) => (
        <RequirePerm code="project:manage" scope="team">
          <span className="inline-flex justify-center gap-1">
            <IconBtn
              icon="pencil"
              label="改名"
              onClick={() => {
                setRenaming(p);
                setRenameTo(p.name);
                setDialogError(null);
              }}
            />
            {p.archivedAt == null ? (
              <IconBtn icon="archive" label="归档" tone="danger" onClick={() => setArchiving(p)} />
            ) : null}
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (!teamId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createProject(teamId, {
        name: trimmed,
        description: description.trim() || undefined,
      });
      setCreating(false);
      setName('');
      setDescription('');
      toast.success(`项目「${trimmed}」已创建`);
      load();
    } catch (e: unknown) {
      // 重名 1001「名称已存在」/ 默认项目保护等服务端文案直接透出
      setDialogError(e instanceof Error ? e.message : '创建项目失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async () => {
    const trimmed = renameTo.trim();
    if (!teamId || !renaming || trimmed.length === 0 || trimmed === renaming.name || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateProject(teamId, renaming.id, { name: trimmed });
      setRenaming(null);
      toast.success('项目已改名');
      load();
    } catch (e: unknown) {
      // 默认项目改名拒（边界格 A：1001「默认项目不可改名」）——透出
      setDialogError(e instanceof Error ? e.message : '改名失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitArchive = async () => {
    if (!teamId || !archiving || submitting) return;
    setSubmitting(true);
    try {
      await client.archiveProject(teamId, archiving.id);
      toast.success(`项目「${archiving.name}」已归档`);
      setArchiving(null);
      load();
    } catch (e: unknown) {
      // 默认项目归档拒（边界格 A）——透出
      toast.error(e instanceof Error ? e.message : '归档失败');
      setArchiving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const columnsFinal = columns.map((c) =>
    c.key === 'actions'
      ? {
          ...c,
          render: (p: ProjectDto) => (
            <RequirePerm code="project:manage" scope="team">
              <span className="inline-flex justify-center gap-1">
                <IconBtn
                  icon="pencil"
                  label={p.archivedAt != null ? '查看（归档行仅可查）' : '改名'}
                  onClick={() => {
                    if (p.archivedAt != null) {
                      toast.success('归档行仅可查看；恢复端点后端 V1 未提供（已登记候选）');
                      return;
                    }
                    setRenaming(p);
                    setRenameTo(p.name);
                    setDialogError(null);
                  }}
                />
                {p.archivedAt == null ? (
                  <IconBtn icon="archive" label="归档" tone="danger" onClick={() => setArchiving(p)} />
                ) : null}
              </span>
            </RequirePerm>
          ),
        }
      : c,
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>项目管理</h2>
          {currentTeam ? <Tag tone="accent">{currentTeam.name}</Tag> : null}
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
              <SearchInput value={keyword} onChange={(v) => { setKeyword(v); pager.reset(); }} placeholder="搜索项目名称或描述…" />
              <Tag tone="accent">共 {projects?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <>
              <label className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
                <input type="checkbox" checked={showArchived} onChange={(e) => { setShowArchived(e.target.checked); pager.reset(); }} />
                含已归档
              </label>
              <RequirePerm code="project:manage" scope="team">
                <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                  新建项目
                </button>
              </RequirePerm>
            </>
          }
        />
        <DataTable
          columns={columnsFinal}
          rows={teamId ? (projects === null ? null : pager.pageRows) : []}
          rowKey={(p) => p.id}
          empty={
            <EmptyState
              icon="archive"
              title={keyword ? '没有匹配的项目' : !teamId ? '选择租户与团队后查看' : showArchived ? '暂无项目（含归档）' : '本团队暂无项目'}
              hint={
                keyword
                  ? '换个关键词试试'
                  : teamId
                    ? '会话新建时必须选择项目（必选语义）；每个团队自带「默认项目」兜底'
                    : '在顶部切换器选择租户与团队后管理本团队的项目'
              }
              action={
                !keyword && teamId ? (
                  <RequirePerm code="project:manage" scope="team">
                    <button type="button" className="btn-primary" onClick={() => setCreating(true)}>
                      新建项目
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
        title="新建项目"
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
          <Field label="项目名称" htmlFor="project-name" hint="本团队内唯一（归档行同占名）；会话新建时将以此选择。">
            <input id="project-name" className="form-control" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：官网重构" />
          </Field>
          <Field label="描述" htmlFor="project-description" hint="可选。">
            <input id="project-description" className="form-control" value={description} onChange={(e) => setDescription(e.target.value)} />
          </Field>
        </div>
      </Modal>

      <Modal
        open={renaming != null}
        title="项目改名"
        onClose={() => setRenaming(null)}
        footer={
          <button type="button" className="btn-primary" disabled={submitting} onClick={() => void submitRename()}>
            保存
          </button>
        }
      >
        <div className="space-y-4">
          <ErrorBanner message={dialogError} />
          <Field label="新名称" htmlFor="project-rename">
            <input id="project-rename" className="form-control" value={renameTo} onChange={(e) => setRenameTo(e.target.value)} />
          </Field>
        </div>
      </Modal>

      <ConfirmDialog
        open={archiving != null}
        title="归档项目"
        message={`归档「${archiving?.name}」？归档后新会话不可再选择该项目，已有会话不受影响（软删，可经「含已归档」查看）；默认项目不可归档。V1 未提供恢复端点。`}
        confirmText="确认归档"
        danger
        submitting={submitting}
        onConfirm={() => void submitArchive()}
        onClose={() => setArchiving(null)}
      />
    </div>
  );
}
