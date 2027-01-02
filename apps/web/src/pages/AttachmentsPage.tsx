// 附件库页（item 316 G7 F-2）：侧栏「资源管理 → 附件库」入口 → 独立库页。
// 数据面 = GET /api/attachments（S1：本人属主 + 我可读会话协作臂，GLOBALVIEW 聚合
// 游标分页，无 total）；下载/删除复用既有 GET|DELETE /api/files/{id}。
// 布局对齐 SessionsPage：main-header + Toolbar（q 防抖 / kind / origin / scope /
// 会话过滤 / 视图切换）+ 网格（AttachmentCard，图片 useInView 懒加载）或列表
// （antd Table，三档归属列）+ 空态两态 / 错误重试 / 加载更多 / 删除确认。
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Input, Modal, Segmented, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { ListAttachmentsQuery } from '@/api/client';
import type { AttachmentDto } from '@/api/types';
import { useMe } from '@/auth/meStore';
import { useOwnershipView } from '@/auth/ownershipView';
import {
  AttachmentCard,
  AttachmentDeleteButton,
  AttachmentDownloadButton,
  AttachmentOriginTag,
  AttachmentOwnerTag,
  AttachmentPreviewButton,
  AttachmentSourceLink,
} from '@/components/AttachmentCard';
import { ArtifactIcon } from '@/components/ArtifactCard';
import { EmptyState } from '@/components/EmptyState';
import { Icon } from '@/components/feIcons';
import { Toolbar } from '@/components/ui-data';
import { msg } from '@/feedback';
import {
  isCollabAttachment,
  KIND_FILTER_OPTIONS,
  kindLabel,
  ORIGIN_FILTER_OPTIONS,
  originGroupOf,
} from '@/utils/attachmentView';
import { formatSize } from '@/utils/attachments';
import { formatTime } from '@/utils/format';
import { Icon as RowIcon, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT } from '@/components/icons';

/** 每页条数（与后端缺省 40 一致；游标 nextCursor 驱动加载更多） */
const PAGE_SIZE = 40;
const VIEW_KEY = 'adk.attachmentsView';
type ViewMode = 'grid' | 'list';
type ScopeFilter = 'all' | 'mine' | 'shared';

function readViewMode(): ViewMode {
  try {
    return localStorage.getItem(VIEW_KEY) === 'list' ? 'list' : 'grid';
  } catch {
    return 'grid';
  }
}

function AttachmentsSkeleton() {
  return (
    <div
      data-testid="attachments-loading"
      className="grid gap-3 [grid-template-columns:repeat(auto-fill,minmax(180px,1fr))]"
    >
      {Array.from({ length: 8 }).map((_, i) => (
        <div
          key={i}
          className="flex h-[210px] flex-col overflow-hidden rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)]"
        >
          <div className="h-[120px] animate-pulse bg-[var(--hover)]" />
          <div className="flex flex-1 flex-col gap-2 p-3">
            <div className="h-3 w-3/4 animate-pulse rounded bg-[var(--hover)]" />
            <div className="h-2.5 w-1/2 animate-pulse rounded bg-[var(--hover)]" />
          </div>
        </div>
      ))}
    </div>
  );
}

export function AttachmentsPage() {
  const client = useApi();
  const { me } = useMe();
  // 归属判定件（item 45 FE-1 单源化）：三档旗标 + 行内 join（团队经 teamId，租户经 tenantId）
  const ownership = useOwnershipView();
  const { multiTeam, multiTenant } = ownership;

  const [items, setItems] = useState<AttachmentDto[] | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null);

  // 过滤条件（q 输入防抖 250ms 后落 q；其余即时生效）
  const [qInput, setQInput] = useState('');
  const [q, setQ] = useState('');
  const [kind, setKind] = useState<number | undefined>(undefined);
  const [origin, setOrigin] = useState<number | undefined>(undefined);
  const [scope, setScope] = useState<ScopeFilter>('all');
  const [sessionFilter, setSessionFilter] = useState<string>('');
  const [view, setView] = useState<ViewMode>(readViewMode);
  const [refreshTick, setRefreshTick] = useState(0);

  // 会话过滤选项（我的会话清单，与 SessionsPage 同款数据面）
  const [sessions, setSessions] = useState<Array<{ id: string; title: string }>>([]);

  // 删除确认
  const [deleting, setDeleting] = useState<AttachmentDto | null>(null);
  const [deletingBusy, setDeletingBusy] = useState(false);

  // 请求代次：过滤变更/重试后旧响应作废（防慢请求覆盖新结果）
  const seqRef = useRef(0);
  const qRef = useRef('');

  /** 过滤条件变更起点：清空当前列表与游标（effect 内禁同步 setState——在事件
   * 处理器/防抖定时器里完成），随后由 effect 按新条件重拉。 */
  const beginFilterChange = useCallback(() => {
    setItems(null);
    setNextCursor(null);
    setLoadError(null);
    setLoadMoreError(null);
  }, []);

  // q 防抖 250ms：仅当 trim 后与已生效值不同才清列表并重拉
  useEffect(() => {
    const timer = window.setTimeout(() => {
      const trimmed = qInput.trim();
      if (trimmed === qRef.current) return;
      qRef.current = trimmed;
      setQ(trimmed);
      setItems(null);
      setNextCursor(null);
      setLoadError(null);
      setLoadMoreError(null);
    }, 250);
    return () => window.clearTimeout(timer);
  }, [qInput]);

  // 会话过滤选项装载（失败静默：仅少「按会话过滤」下拉项，不影响主列表）
  useEffect(() => {
    let alive = true;
    void client
      .listAllSessions('', 200)
      .then((pg) => {
        if (!alive) return;
        setSessions((pg.items ?? []).map((s) => ({ id: s.id, title: s.title || '未命名' })));
      })
      .catch(() => {
        // 静默降级
      });
    return () => {
      alive = false;
    };
  }, [client]);

  const queryOf = useCallback(
    (before?: string): ListAttachmentsQuery => ({
      ...(scope !== 'all' ? { scope } : {}),
      ...(kind !== undefined ? { kind } : {}),
      ...(origin !== undefined ? { origin } : {}),
      ...(sessionFilter ? { session_id: sessionFilter } : {}),
      ...(q ? { q } : {}),
      ...(before ? { before } : {}),
      limit: PAGE_SIZE,
    }),
    [scope, kind, origin, sessionFilter, q],
  );

  // 首屏/过滤变更/重试拉取（游标分页第一页；响应只在代次匹配时落地）
  useEffect(() => {
    let alive = true;
    const seq = ++seqRef.current;
    const query: ListAttachmentsQuery = {
      ...(scope !== 'all' ? { scope } : {}),
      ...(kind !== undefined ? { kind } : {}),
      ...(origin !== undefined ? { origin } : {}),
      ...(sessionFilter ? { session_id: sessionFilter } : {}),
      ...(q ? { q } : {}),
      limit: PAGE_SIZE,
    };
    void client.listAttachments(query).then(
      (pg) => {
        if (!alive || seq !== seqRef.current) return;
        setItems(pg.items ?? []);
        setNextCursor(pg.nextCursor ?? null);
        setLoadError(null);
      },
      (e: unknown) => {
        if (!alive || seq !== seqRef.current) return;
        setLoadError(e instanceof Error ? e.message : '附件库加载失败');
        setItems([]);
        setNextCursor(null);
      },
    );
    return () => {
      alive = false;
    };
  }, [client, scope, kind, origin, sessionFilter, q, refreshTick]);

  const loadMore = async () => {
    if (!nextCursor || loadingMore) return;
    setLoadingMore(true);
    const seq = seqRef.current;
    try {
      const pg = await client.listAttachments(queryOf(nextCursor));
      if (seq !== seqRef.current) return;
      setItems((prev) => {
        const seen = new Set((prev ?? []).map((a) => a.id));
        return [...(prev ?? []), ...(pg.items ?? []).filter((a) => !seen.has(a.id))];
      });
      setNextCursor(pg.nextCursor ?? null);
      setLoadMoreError(null);
    } catch (e: unknown) {
      if (seq === seqRef.current) {
        setLoadMoreError(e instanceof Error ? e.message : '加载更多失败');
      }
    } finally {
      setLoadingMore(false);
    }
  };

  const retry = () => {
    setItems(null);
    setLoadError(null);
    setLoadMoreError(null);
    setNextCursor(null);
    setRefreshTick((v) => v + 1);
  };

  const confirmDelete = async () => {
    if (!deleting || deletingBusy) return;
    setDeletingBusy(true);
    try {
      await client.deleteFile(deleting.id);
      msg.success('附件已删除');
      setItems((prev) => {
        const rest = (prev ?? []).filter((a) => a.id !== deleting.id);
        return rest;
      });
      setDeleting(null);
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除附件失败');
    } finally {
      setDeletingBusy(false);
    }
  };

  const changeView = (next: ViewMode) => {
    setView(next);
    try {
      localStorage.setItem(VIEW_KEY, next);
    } catch {
      // 存储不可用：仅内存态生效
    }
  };

  const hasFilter =
    q.length > 0 ||
    kind !== undefined ||
    origin !== undefined ||
    scope !== 'all' ||
    sessionFilter !== '';

  const sessionOptions = useMemo(
    () => [
      { value: 'none', label: '未关联会话' },
      ...sessions.map((s) => ({ value: s.id, label: s.title })),
    ],
    [sessions],
  );

  const meUserId = me?.user.id ?? null;
  const collabOf = (att: AttachmentDto) => isCollabAttachment(att, meUserId);

  // 来源分组（item 331 UX 329 P-C）：交付面=上传(1)∪视觉产物(2)、过程面=
  // workspace(3)∪框架(4)（默认折叠——模型工作过程的临时脚本/中间文件收纳不消失，
  // 下载/删除照常）、其他=存量 0/未知值兜底；空组不渲染。列表端点/DTO 零改动。
  const [processCollapsed, setProcessCollapsed] = useState(true);
  const originSections = useMemo(() => {
    const buckets: AttachmentDto[][] = [[], [], []];
    for (const a of items ?? []) buckets[originGroupOf(a.origin)]!.push(a);
    return [
      { key: 'deliverable', title: '上传与交付', list: buckets[0]!, collapsible: false },
      { key: 'process', title: '过程产物', list: buckets[1]!, collapsible: true },
      { key: 'other', title: '其他', list: buckets[2]!, collapsible: false },
    ].filter((s) => s.list.length > 0);
  }, [items]);
  // 来源筛选显式命中过程面（origin=3/4）时强制展开（用户点名要看过程产物，
  // 折叠成默认态反而藏目标）
  const processForcedOpen = origin === 3 || origin === 4;

  const columns: ColumnsType<AttachmentDto> = [
    {
      title: '文件名',
      key: 'filename',
      minWidth: 240,
      ellipsis: true,
      render: (_, att) => (
        <div className="flex min-w-0 items-center gap-2">
          <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
            <ArtifactIcon mime={att.mime} />
          </span>
          <span
            className="min-w-0 truncate font-semibold text-[var(--text-h)]"
            title={att.filename}
            data-testid="attachment-row-filename"
          >
            {att.filename}
          </span>
          <AttachmentOwnerTag collab={collabOf(att)} />
        </div>
      ),
    },
    {
      title: '类型',
      key: 'kind',
      width: 150,
      render: (_, att) => (
        <span className="text-xs text-[var(--muted)]">
          {kindLabel(att.kind)} · {att.mime}
        </span>
      ),
    },
    {
      title: '来源',
      key: 'origin',
      width: 120,
      render: (_, att) => <AttachmentOriginTag att={att} />,
    },
    {
      title: '大小',
      key: 'size',
      width: 100,
      render: (_, att) => <span className="cell-muted">{formatSize(Number(att.size))}</span>,
    },
    {
      title: '来源会话',
      key: 'session',
      width: 180,
      ellipsis: true,
      render: (_, att) => <AttachmentSourceLink att={att} />,
    },
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 130,
            render: (_, att) => (
              <span className="text-xs" data-testid="attachment-team-name">
                {ownership.teamNameOf(att.teamId)}
              </span>
            ),
          } as ColumnsType<AttachmentDto>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 130,
            render: (_, att) => (
              <span className="text-xs" data-testid="attachment-tenant-name">
                {ownership.tenantNameById(att.tenantId)}
              </span>
            ),
          } as ColumnsType<AttachmentDto>[number],
        ]
      : []),
    {
      title: '创建时间',
      key: 'createdAt',
      width: 170,
      render: (_, att) => <span className="cell-muted">{formatTime(att.createdAt)}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 190,
      align: 'center',
      render: (_, att) => (
        <div
          className="flex items-center justify-center gap-1.5"
          onClick={(e) => e.stopPropagation()}
        >
          <AttachmentPreviewButton att={att} />
          <AttachmentDownloadButton att={att} />
          <AttachmentDeleteButton att={att} onDelete={setDeleting} />
        </div>
      ),
    },
  ];

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>附件库</h2>
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 主页
          </Link>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col px-6 py-5">
        <Toolbar
          left={
            <>
              <Input
                allowClear
                aria-label="搜索附件文件名"
                prefix={<Icon name="search" size={14} className="text-[var(--muted)]" />}
                value={qInput}
                onChange={(e) => setQInput(e.target.value)}
                placeholder="搜索文件名…"
                style={{ width: 240 }}
              />
              <Select
                aria-label="按类型筛选"
                className="min-w-28"
                virtual={false}
                allowClear
                value={kind}
                onChange={(v) => {
                  beginFilterChange();
                  setKind(v === undefined || v === null ? undefined : Number(v));
                }}
                placeholder="全部类型"
                options={KIND_FILTER_OPTIONS}
              />
              <Select
                aria-label="按来源筛选"
                className="min-w-32"
                virtual={false}
                allowClear
                value={origin}
                onChange={(v) => {
                  beginFilterChange();
                  setOrigin(v === undefined || v === null ? undefined : Number(v));
                }}
                placeholder="全部来源"
                options={ORIGIN_FILTER_OPTIONS.map((o) => ({ value: o.value, label: o.label }))}
              />
              <Select
                aria-label="按范围筛选"
                className="min-w-28"
                virtual={false}
                value={scope}
                onChange={(v) => {
                  beginFilterChange();
                  setScope(v as ScopeFilter);
                }}
                options={[
                  { value: 'all', label: '全部' },
                  { value: 'mine', label: '我的' },
                  { value: 'shared', label: '协作' },
                ]}
              />
              <Select
                aria-label="按会话筛选"
                className="min-w-36"
                virtual={false}
                allowClear
                value={sessionFilter || undefined}
                onChange={(v) => {
                  beginFilterChange();
                  setSessionFilter(v ?? '');
                }}
                placeholder="全部会话"
                options={sessionOptions}
              />
            </>
          }
          right={
            <div className="flex items-center gap-3">
              <span className="text-xs text-[var(--muted)]" data-testid="attachments-count">
                已加载 {items?.length ?? 0} 项
              </span>
              <div role="group" aria-label="视图切换">
                <Segmented
                  value={view}
                  onChange={(v) => changeView(v as ViewMode)}
                  options={[
                    { label: '网格', value: 'grid' },
                    { label: '列表', value: 'list' },
                  ]}
                />
              </div>
            </div>
          }
        />

        <div className="flex-1 overflow-auto">
          {loadError ? (
            <Alert
              type="error"
              showIcon
              data-testid="attachments-error"
              message={loadError}
              className="mb-3"
              action={
                <Button size="small" onClick={retry} data-testid="attachments-retry">
                  重试
                </Button>
              }
            />
          ) : items === null ? (
            <AttachmentsSkeleton />
          ) : items.length === 0 ? (
            <div data-testid="attachments-empty">
              {hasFilter ? (
                <EmptyState
                  variant="no-match"
                  icon="search"
                  title="没有匹配的附件"
                  hint="换个关键词或调整筛选条件试试"
                />
              ) : (
                <EmptyState
                  icon="inbox"
                  title="还没有附件或产物"
                  hint="在会话里上传文件或让模型生成产物后，会出现在这里"
                  action={
                    <Link to="/sessions">
                      <Button type="primary">去会话</Button>
                    </Link>
                  }
                />
              )}
            </div>
          ) : (
            /* 来源分组视图（item 331 P-C）：各空组不渲染；过程产物组默认折叠
                （origin 筛选显式命中 3/4 时强制展开）；网格/列表两视图组内同构 */
            <>
              {originSections.map((s) => {
                const collapsed = s.collapsible && processCollapsed && !processForcedOpen;
                const content =
                  view === 'grid' ? (
                    <div
                      data-testid="attachments-grid"
                      className="grid gap-3 [grid-template-columns:repeat(auto-fill,minmax(180px,1fr))]"
                    >
                      {s.list.map((att) => (
                        <AttachmentCard
                          key={att.id}
                          att={att}
                          view="grid"
                          collab={collabOf(att)}
                          ownership={ownership}
                          onDelete={setDeleting}
                        />
                      ))}
                    </div>
                  ) : (
                    <div data-testid="attachments-table" className="flex-1 overflow-auto">
                      <Table
                        size="middle"
                        columns={columns}
                        dataSource={s.list}
                        rowKey="id"
                        pagination={false}
                        locale={{ emptyText: <EmptyState icon="inbox" title="还没有附件或产物" /> }}
                      />
                    </div>
                  );
                return (
                  <section
                    key={s.key}
                    className="mb-5 last:mb-0"
                    data-testid={`attachments-section-${s.key}`}
                  >
                    {s.collapsible ? (
                      <button
                        type="button"
                        data-testid="attachments-group-process"
                        aria-expanded={!collapsed}
                        onClick={() => setProcessCollapsed((v) => !v)}
                        title={
                          collapsed
                            ? '展开过程产物（模型工作过程的临时脚本/中间文件）'
                            : '收起过程产物'
                        }
                        className="mb-2 flex w-full items-center gap-1.5 text-left text-[13px] font-semibold text-[var(--text-h)]"
                      >
                        <RowIcon size={14} className="shrink-0 text-[var(--muted)]">
                          {collapsed ? ICON_CHEVRON_RIGHT : ICON_CHEVRON_DOWN}
                        </RowIcon>
                        过程产物
                        <span className="text-xs font-normal text-[var(--muted)]">
                          （{s.list.length}）
                        </span>
                        {collapsed ? (
                          <span className="text-xs font-normal text-[var(--muted)]">
                            ——默认收纳，点开查看（下载/删除不受影响）
                          </span>
                        ) : null}
                      </button>
                    ) : (
                      <div className="mb-2 flex items-center gap-2 text-[13px] font-semibold text-[var(--text-h)]">
                        {s.title}
                        <span className="text-xs font-normal text-[var(--muted)]">
                          （{s.list.length}）
                        </span>
                      </div>
                    )}
                    {!collapsed ? content : null}
                  </section>
                );
              })}
            </>
          )}
        </div>

        {items !== null && items.length > 0 ? (
          <div className="mt-4 flex flex-col items-center gap-2">
            {loadMoreError ? (
              <Alert
                type="error"
                showIcon
                message={loadMoreError}
                data-testid="attachments-load-more-error"
              />
            ) : null}
            {nextCursor ? (
              <Button
                onClick={() => void loadMore()}
                loading={loadingMore}
                data-testid="attachments-load-more"
              >
                加载更多
              </Button>
            ) : (
              <span className="text-xs text-[var(--muted)]" data-testid="attachments-all-loaded">
                已显示全部
              </span>
            )}
          </div>
        ) : null}
      </main>

      {/* 删除确认：明示会话卡降级后果（DELETE /api/files/{id} 硬删既有语义） */}
      <Modal
        open={deleting !== null}
        title="删除附件"
        destroyOnHidden
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={deletingBusy}
        onOk={() => void confirmDelete()}
        onCancel={() => {
          if (deletingBusy) return;
          setDeleting(null);
        }}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除附件「${deleting?.filename ?? ''}」？删除后不可恢复；若该附件在会话中被引用，对应产物卡会降级为不可预览。`}
        </p>
        {deleting ? (
          <div className="mt-2 flex items-center gap-1.5 text-xs text-[var(--muted)]">
            <Tag style={{ marginInlineEnd: 0 }}>{kindLabel(deleting.kind)}</Tag>
            <span>{formatSize(Number(deleting.size))}</span>
            <span>·</span>
            <span>{formatTime(deleting.createdAt)}</span>
          </div>
        ) : null}
      </Modal>
    </div>
  );
}
