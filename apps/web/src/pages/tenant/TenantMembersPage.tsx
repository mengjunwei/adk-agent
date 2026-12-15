// 租户成员（RBAC 精简派生视图）：只读——各团队成员并集 + 行内来源团队标注
//（一人多团队多行；teamId/teamName/角色随行）。成员增删改统一归团队页
//（/api/teams/{id}/members）——本页 add/patch/remove 退役；邀请一步化后新成员
// 建号即入首租户默认团队，无需本页操作。门控：menu:tenant_members；读 member:manage。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Input, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { TenantMemberRow } from '@/api/types';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { formatTime } from '@/utils/format';

export function TenantMembersPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const [members, setMembers] = useState<TenantMemberRow[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listTenantMembers(tenantId)
      .then((rows) => {
        setLoadError(null);
        setMembers(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '成员列表加载失败');
        setMembers([]);
      });
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = members ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (m) =>
        m.displayName.toLowerCase().includes(k) ||
        (m.username ?? '').toLowerCase().includes(k) ||
        m.teamName.toLowerCase().includes(k) ||
        m.roleCode.toLowerCase().includes(k),
    );
  }, [members, keyword]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<TenantMemberRow> = [
    {
      title: '成员',
      dataIndex: 'displayName',
      ellipsis: true,
      render: (_, m) => <span className="cell-title">{m.displayName || '—'}</span>,
    },
    {
      title: '用户名',
      dataIndex: 'username',
      ellipsis: true,
      render: (_, m) => <span className="cell-muted">{m.username ?? '—'}</span>,
    },
    {
      // RBAC 派生视图核心列：来源团队（一人多团队=多行，各标注其团队）
      title: '来源团队',
      dataIndex: 'teamName',
      ellipsis: true,
      render: (_, m) => <span className="cell-muted">{m.teamName}</span>,
    },
    {
      title: '角色（团队内）',
      dataIndex: 'roleCode',
      width: 160,
      render: (_, m) => <Tag color="processing">{m.roleName || m.roleCode}</Tag>,
    },
    {
      title: '加入时间',
      dataIndex: 'joinedAt',
      width: 176,
      render: (_, m) => <span className="cell-muted">{formatTime(m.joinedAt)}</span>,
    },
  ];

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>租户成员</h2>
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
                placeholder="搜索成员、用户名、团队或角色…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {members?.length ?? 0} 条归属</Tag>
            </>
          }
          right={
            <span className="text-xs text-[var(--muted)]">
              成员增删改在团队页进行；本页为各团队成员并集（只读）
            </span>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={members === null ? undefined : pager.pageRows}
            rowKey={(m) => `${m.userId}:${m.teamId}`}
            loading={members === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="users"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={keyword ? '没有匹配的成员' : '暂无成员'}
                  hint={
                    keyword
                      ? '换个关键词或调整筛选条件试试'
                      : '新成员经邀请建号即自动加入首租户默认团队；如需添加/移除/调整角色，请前往对应团队页操作'
                  }
                />
              ),
            }}
          />
        </div>
        <Pager pager={pager} />
      </main>
    </div>
  );
}
