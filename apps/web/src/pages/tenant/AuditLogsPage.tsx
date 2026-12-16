// 审计日志（三缺页 UI 之一）：只读检索列表——userId/operation 过滤 + before 游标
// 「加载更多」（createdAt 兼作游标，增量追加）+ Table（时间/操作/资源/用户/详情/IP）。
// audit feature 未装配节点 GET 404 → 降级空态提示（非缺陷）。门控：audit:read。
// 骨架同管理页款（Toolbar+Table+EmptyState+Pager），密度对齐 cortex。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Input, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { AuditLogRow } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { formatTime } from '@/utils/format';

const PAGE_LIMIT = 50;

export function AuditLogsPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const [rows, setRows] = useState<AuditLogRow[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  // feature 未装配（404）标记：空态文案切降级提示
  const [notAvailable, setNotAvailable] = useState(false);
  const [keyword, setKeyword] = useState('');
  // operation 过滤（后端精确匹配参数；输入即过滤，加载更多透传）
  const [operationFilter, setOperationFilter] = useState('');
  // 增量游标（本页末行 createdAt；null=无更多）
  const [cursor, setCursor] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listAuditLogs(tenantId, {
        operation: operationFilter.trim() || undefined,
        limit: PAGE_LIMIT,
      })
      .then((items) => {
        setLoadError(null);
        setNotAvailable(false);
        setRows(items);
        setCursor(items.length >= PAGE_LIMIT ? (items[items.length - 1]?.createdAt ?? null) : null);
      })
      .catch((e: unknown) => {
        // 404 = audit feature 未装配（本节点无检索面）：降级提示而非错误横幅
        if (e instanceof Error && /404|不存在|NotFound/i.test(e.message)) {
          setNotAvailable(true);
          setRows([]);
          return;
        }
        setLoadError(e instanceof Error ? e.message : '审计日志加载失败');
        setRows([]);
      });
  }, [client, tenantId, operationFilter]);

  useEffect(() => {
    load();
  }, [load]);

  const loadMore = useCallback(() => {
    if (!tenantId || cursor == null || loadingMore) return;
    setLoadingMore(true);
    void client
      .listAuditLogs(tenantId, {
        operation: operationFilter.trim() || undefined,
        before: cursor,
        limit: PAGE_LIMIT,
      })
      .then((items) => {
        setRows((prev) => [...(prev ?? []), ...items]);
        setCursor(items.length >= PAGE_LIMIT ? (items[items.length - 1]?.createdAt ?? null) : null);
      })
      .catch(() => setCursor(null))
      .finally(() => setLoadingMore(false));
  }, [client, tenantId, cursor, loadingMore, operationFilter]);

  const filtered = useMemo(() => {
    const list = rows ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return list;
    // 本地模糊：操作/资源类型/资源ID/详情/IP/用户
    return list.filter(
      (r) =>
        r.operation.toLowerCase().includes(k) ||
        r.resourceType.toLowerCase().includes(k) ||
        (r.resourceId ?? '').toLowerCase().includes(k) ||
        (typeof r.detail === 'string' ? r.detail : r.detail != null ? JSON.stringify(r.detail) : '').toLowerCase().includes(k) ||
        r.ip.toLowerCase().includes(k) ||
        (r.userId ?? '').toLowerCase().includes(k),
    );
  }, [rows, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<AuditLogRow> = [
    {
      title: '时间',
      dataIndex: 'createdAt',
      width: 176,
      render: (_, r) => <span className="cell-muted">{formatTime(r.createdAt)}</span>,
    },
    {
      title: '操作',
      dataIndex: 'operation',
      ellipsis: true,
      render: (_, r) => <span className="cell-title font-mono text-[13px]">{r.operation}</span>,
    },
    {
      title: '资源类型',
      dataIndex: 'resourceType',
      width: 140,
      render: (_, r) => <Tag>{r.resourceType || '—'}</Tag>,
    },
    {
      title: '资源 ID',
      dataIndex: 'resourceId',
      ellipsis: true,
      render: (_, r) => <span className="cell-muted font-mono text-xs">{r.resourceId ?? '—'}</span>,
    },
    {
      title: '用户',
      dataIndex: 'userId',
      width: 220,
      ellipsis: true,
      render: (_, r) => <span className="cell-muted font-mono text-xs">{r.userId ?? '系统'}</span>,
    },
    {
      title: '详情',
      dataIndex: 'detail',
      ellipsis: { showTitle: true },
      // detail 实测为 JsonValue（对象 {status,trace_id}）——直接渲染对象会崩 React 整树（owner 终验白屏实证）
      render: (_, r) => (
        <span className="cell-muted truncate text-[13px]">
          {r.detail == null ? '—' : typeof r.detail === 'string' ? r.detail : JSON.stringify(r.detail)}
        </span>
      ),
    },
    {
      title: 'IP',
      dataIndex: 'ip',
      width: 140,
      ellipsis: true,
      render: (_, r) => <span className="cell-muted font-mono text-xs">{r.ip || '—'}</span>,
    },
  ];

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>审计日志</h2>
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
                placeholder="搜索操作、资源、详情或 IP…"
                style={{ width: 224 }}
              />
              <Input
                allowClear
                value={operationFilter}
                onChange={(e) => {
                  setOperationFilter(e.target.value);
                  pager.reset();
                }}
                placeholder="按操作精确过滤（如 tool.call）"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {filtered.length} 条</Tag>
            </>
          }
          right={
            <RequirePerm code="audit:read" scope="tenant">
              <span className="text-xs text-[var(--muted)]">只读；增量游标按时间倒序翻页</span>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={rows === null ? undefined : pager.pageRows}
            rowKey="id"
            loading={rows === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="archive"
                  variant={keyword || operationFilter ? 'no-match' : 'no-data'}
                  title={
                    keyword || operationFilter
                      ? '没有匹配的审计记录'
                      : notAvailable
                        ? '本节点未开启审计检索'
                        : '暂无审计记录'
                  }
                  hint={
                    keyword || operationFilter
                      ? '换个关键词或调整过滤条件试试'
                      : notAvailable
                        ? '当前节点 audit feature 未装配（检索面 404）；由部署侧启用后此处即可查看'
                        : '系统操作（工具调用/治理动作等）将在此留痕，时间倒序展示'
                  }
                />
              ),
            }}
          />
        </div>
        {cursor != null && !keyword ? (
          <button type="button" className="sb-more hide-c" disabled={loadingMore} onClick={loadMore}>
            {loadingMore ? '加载中…' : '加载更多'}
          </button>
        ) : null}
        <Pager pager={pager} />
      </main>
    </div>
  );
}
