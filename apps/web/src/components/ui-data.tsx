// 数据展示共享件（批5-1 收敛后余量）：Toolbar（.page-toolbar 布局容器，antd 无对应
// 必要性）、Pager（antd 分页条）、useClientPage（客户端分页状态源）。
// 其余 FE1b 件（DataTable/Tag/IconBtn/EmptyState/旧 Pagination/TableSkeleton/
// SearchInput）已随十页换装退役——页面直用 antd Table/Tag/Button/Empty/Input。
import { useState } from 'react';
import { Pagination as AntdPagination } from 'antd';

// ---- Toolbar（.page-toolbar 既有类：卡片化顶栏）----

export function Toolbar(props: { left?: React.ReactNode; right?: React.ReactNode }) {
  return (
    <div className="page-toolbar">
      <div className="page-toolbar-left">{props.left}</div>
      <div className="page-toolbar-right">{props.right}</div>
    </div>
  );
}

// ---- 客户端分页 hook（页面侧：keyword 变化回第一页）----

export function useClientPage<T>(rows: T[], pageSizeDefault = 20) {
  const [page, setPage] = useState(1);
  const [pageSize, setPageSizeRaw] = useState(pageSizeDefault);
  const total = rows.length;
  const pageRows = rows.slice((page - 1) * pageSize, page * pageSize);
  return {
    page,
    pageSize,
    total,
    pageRows,
    setPage,
    setPageSize(s: number) {
      setPageSizeRaw(s);
      setPage(1);
    },
    /** 搜索词变化时调用：回第一页 */
    reset() {
      setPage(1);
    },
  };
}

// ---- Pager（批5-1 antd 版共享分页条）：接 useClientPage 状态源；
// testid=pagination 保持 E2E 锚，文案「共 N 条」沿用。 ----

export function Pager(props: { pager: ReturnType<typeof useClientPage> }) {
  const { pager } = props;
  return (
    <nav
      className="mt-3.5 flex flex-shrink-0 justify-end text-xs text-[var(--muted)]"
      data-testid="pagination"
    >
      <AntdPagination
        size="small"
        current={pager.page}
        pageSize={pager.pageSize}
        total={pager.total}
        showSizeChanger
        pageSizeOptions={[10, 20, 50, 100]}
        showTotal={(t) => `共 ${t} 条`}
        onChange={(p, s) => {
          if (s !== pager.pageSize) pager.setPageSize(s);
          else pager.setPage(p);
        }}
      />
    </nav>
  );
}
