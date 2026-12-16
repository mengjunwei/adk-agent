// 共享选人组件（FE2 · people 面板核心，cortex UserSelector 模式）：
// 数据源可配（团队全体成员 people / 租户成员清单），前端过滤 + exclude 响应式
// 排除已选项（prop 变化即时重算，防「刚移除的成员选不回来」）、label "名称（用户名）"。
// 无新依赖；隔离口径：数据源永远由父组件按当前 teamId 拉取，本组件不持有 teamId。
import { useMemo, useState } from 'react';

import { Icon } from './feIcons';

export interface UserSelectorProps {
  /** 候选清单（父组件拉取并传入——本地模式=父按 teamId 拉；远程模式=父按关键词
   * 调目录搜索灌入，配合 onKeywordChange） */
  candidates: Array<{ userId: string; username: string | null; displayName: string }>;
  /** 远程搜索模式：keyword 变化上抛父组件（父防抖调目录搜索灌新 candidates）；
   * 提供后本组件跳过本地关键词过滤（过滤在服务端） */
  onKeywordChange?: (keyword: string) => void;
  /** 排除的用户 id（如已在团队/授权内的成员）；响应式——prop 变化即时重算 */
  exclude?: string[];
  value: string;
  onChange(userId: string): void;
  placeholder?: string;
  /** 无候选时的空态文案 */
  emptyText?: string;
  testId?: string;
}

function labelOf(m: { userId: string; username: string | null; displayName: string }): string {
  const name = m.displayName || m.username || m.userId;
  return m.username && m.username !== name ? `${name}（${m.username}）` : name;
}

export function UserSelector(props: UserSelectorProps) {
  const [keyword, setKeyword] = useState('');
  const remote = props.onKeywordChange != null;

  const onKeyword = (k: string) => {
    setKeyword(k);
    props.onKeywordChange?.(k);
  };

  // exclude 响应式：展示层过滤，prop 变化即时生效；本地模式附加关键词过滤
  //（远程模式过滤在服务端，关键词不参与本地过滤）
  const options = useMemo(() => {
    const ex = new Set(props.exclude ?? []);
    const k = remote ? '' : keyword.trim().toLowerCase();
    return props.candidates
      .filter((m) => !ex.has(m.userId))
      .filter(
        (m) =>
          !k ||
          m.displayName.toLowerCase().includes(k) ||
          (m.username ?? '').toLowerCase().includes(k),
      );
  }, [props.candidates, props.exclude, keyword, remote]);

  const selected = props.candidates.find((m) => m.userId === props.value);

  return (
    <div data-testid={props.testId ?? 'user-selector'}>
      {/* 已选回显（含在候选中被 exclude 的——排除只影响候选清单，不影响回显） */}
      {selected ? (
        <div className="mb-1.5 flex items-center gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--accent-dim)] px-2.5 py-1 text-[13px] text-[var(--text)]">
          <Icon name="user" size={13} className="text-[var(--accent)]" />
          {labelOf(selected)}
        </div>
      ) : null}
      <div className="relative">
        <Icon
          name="search"
          size={14}
          className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--muted)]"
        />
        <input
          className="form-control w-full pl-8"
          value={keyword}
          placeholder={props.placeholder ?? '搜索成员…'}
          onChange={(e) => onKeyword(e.target.value)}
        />
      </div>
      <div className="mt-1.5 max-h-44 overflow-y-auto rounded-[var(--radius-sm)] border border-[var(--border)]">
        {options.length === 0 ? (
          <div className="px-3 py-2 text-xs text-[var(--muted)]">
            {props.emptyText ?? '没有可选成员'}
          </div>
        ) : (
          options.map((m) => (
            <button
              key={m.userId}
              type="button"
              className={`flex w-full cursor-pointer items-center justify-between gap-2 border-b border-[var(--border)] px-3 py-1.5 text-left text-[13px] last:border-b-0 hover:bg-[rgba(56,189,248,0.07)] ${
                m.userId === props.value ? 'bg-[var(--accent-dim)] text-[var(--accent)]' : 'text-[var(--text)]'
              }`}
              onClick={() => props.onChange(m.userId)}
            >
              <span className="truncate">{labelOf(m)}</span>
              {'roleName' in m ? (
                <span className="cell-muted shrink-0">
                  {(m as { roleName?: string; roleCode?: string }).roleName ||
                    (m as { roleCode?: string }).roleCode}
                </span>
              ) : null}
            </button>
          ))
        )}
      </div>
    </div>
  );
}
