// 管理页统一筛选栏（批5-4 筛选升级）：关键词 + 状态 + 页面专属筛选插槽（extra），
// 一处实现多页复用；AND 叠加由各页面侧过滤实现（团队级数据量，前端过滤足够）。
// 结果计数与新建按钮仍归页面 Toolbar 布局（本组件只做筛选控件簇）。
import { Input, Select } from 'antd';
import type { ReactNode } from 'react';
import { Icon } from './feIcons';

export type StatusFilter = '' | 'enabled' | 'disabled';

export function FilterBar(props: {
  keyword: string;
  keywordPlaceholder: string;
  onKeywordChange(v: string): void;
  status: StatusFilter;
  onStatusChange(v: StatusFilter): void;
  /** 页面专属筛选控件（标签多选/协议/传输等），渲染在状态筛选之后 */
  extra?: ReactNode;
  /** 过滤后计数（展示「共 N 个」——按过滤后口径计，与列表一致） */
  resultCount?: number;
}) {
  return (
    <>
      <Input
        allowClear
        prefix={<Icon name="search" size={14} className="text-[var(--muted)]" />}
        value={props.keyword}
        onChange={(e) => props.onKeywordChange(e.target.value)}
        placeholder={props.keywordPlaceholder}
        style={{ width: 320 }}
      />
      <Select
        aria-label="按状态筛选"
        className="w-24"
        virtual={false}
        value={props.status}
        onChange={(v) => props.onStatusChange(v)}
        options={[
          { value: '', label: '全部状态' },
          { value: 'enabled', label: '启用' },
          { value: 'disabled', label: '停用' },
        ]}
      />
      {props.extra}
      {props.resultCount != null ? (
        <span className="text-xs text-[var(--muted)]">共 {props.resultCount} 个</span>
      ) : null}
    </>
  );
}

/** 通用状态判定：''=全部；enabled/disabled 按布尔字段过滤。 */
export function matchStatus(status: StatusFilter, enabled: boolean): boolean {
  return status === '' || (status === 'enabled' ? enabled : !enabled);
}
