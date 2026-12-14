// 权限勾选树（FE1b 草稿）：PermCheckTree——scope→kind 两级分组 + 小节全选三态。
// 设计依据：seed_perm_items 播种 parent_id 一律 None（authz/perms.rs:317），
// perm-tree 实际无层级——树形分组由前端按 scope→kind 语义实现，不依赖后端。
// 提交值 = 勾选码全集（含小节全选勾入的码）；平台码不在租户/团队角色编辑面出现。
import { useMemo } from 'react';
import type { PermItemDto } from '@/api/types';
import { Icon } from './feIcons';

/** 码 → 中文说明（30 码目录，authz/perms.rs CATALOG 对齐；目录外码回落原文）。 */
export const PERM_LABELS: Record<string, string> = {
  // 平台
  'tenant:manage': '租户管理',
  'user:manage': '账号管理',
  'menu:platform': '平台菜单',
  'menu:tenants': '菜单·租户管理',
  'menu:accounts': '菜单·账号管理',
  // 租户
  'team:manage': '团队管理',
  'member:manage': '成员管理',
  'role:manage': '角色管理',
  'audit:read': '审计读取',
  'rules:manage': '规则管理',
  'scheduler:manage': '计划任务管理',
  'menu:tenant': '租户菜单',
  'menu:teams': '菜单·团队管理',
  'menu:tenant_members': '菜单·租户成员',
  'menu:roles': '菜单·角色管理',
  // 团队
  'project:read': '项目查看',
  'project:manage': '项目管理',
  'menu:projects': '菜单·项目管理',
  'team:manage_members': '团队成员管理',
  'provider:read': '模型供应商查看',
  'provider:use': '模型供应商使用',
  'provider:manage': '模型供应商管理',
  'skill:read': '技能查看',
  'skill:use': '技能使用',
  'skill:manage': '技能管理',
  'mcp:read': 'MCP 查看',
  'mcp:use': 'MCP 使用',
  'mcp:manage': 'MCP 管理',
  'session:create': '创建会话',
  'session:manage_any': '管理全部会话',
  'menu:sessions': '菜单·会话',
  'menu:team': '团队菜单',
  'menu:team_members': '菜单·团队成员',
};

type Scope = 'tenant' | 'team';
type Kind = 1 | 2;

const KIND_LABEL: Record<Kind, string> = { 1: '菜单权限', 2: '资源权限' };

interface Section {
  scope: Scope;
  kind: Kind;
  codes: PermItemDto[];
}

const SCOPE_LABEL: Record<Scope, string> = { tenant: '租户权限', team: '团队权限' };

export function PermCheckTree(props: {
  items: PermItemDto[];
  /** 角色级：租户级角色可勾租户+团队码；团队级角色仅团队码 */
  scopes: Scope[];
  selected: ReadonlySet<string>;
  onChange(next: Set<string>): void;
  testId?: string;
}) {
  const sections = useMemo<Section[]>(() => {
    const out: Section[] = [];
    for (const scope of props.scopes) {
      for (const kind of [1, 2] as Kind[]) {
        const codes = props.items.filter((it) => it.scope === scope && it.kind === kind);
        if (codes.length > 0) out.push({ scope, kind, codes });
      }
    }
    return out;
  }, [props.items, props.scopes]);

  if (props.items.length === 0) {
    return <p className="text-sm text-[var(--muted)]">权限目录加载失败或为空</p>;
  }

  return (
    <div className="space-y-3" data-testid={props.testId ?? 'perm-tree'}>
      {sections.map((s) => {
        const allOn = s.codes.every((c) => props.selected.has(c.code));
        const someOn = s.codes.some((c) => props.selected.has(c.code));
        return (
          <div
            key={`${s.scope}:${s.kind}`}
            className="rounded-[var(--radius-sm)] border border-[var(--border)]"
          >
            <label className="flex items-center gap-2 border-b border-[var(--border)] px-3 py-2">
              <input
                type="checkbox"
                data-testid={`perm-section-${s.scope}-${s.kind}`}
                checked={allOn}
                ref={(el) => {
                  if (el) el.indeterminate = !allOn && someOn;
                }}
                onChange={() => {
                  const next = new Set(props.selected);
                  for (const c of s.codes) {
                    if (allOn) next.delete(c.code);
                    else next.add(c.code);
                  }
                  props.onChange(next);
                }}
              />
              <span className="text-[13px] font-medium text-[var(--text-h)]">
                {SCOPE_LABEL[s.scope]} · {KIND_LABEL[s.kind]}
              </span>
              <span className="ml-auto text-xs text-[var(--muted)]">
                {s.codes.filter((c) => props.selected.has(c.code)).length}/{s.codes.length}
              </span>
            </label>
            <div className="grid grid-cols-2 gap-x-4 gap-y-0.5 px-3 py-2">
              {s.codes.map((c) => (
                <label key={c.code} className="flex items-center gap-2 py-1 text-[13px] text-[var(--text)]">
                  <input
                    type="checkbox"
                    data-testid={`perm-code-${c.code}`}
                    checked={props.selected.has(c.code)}
                    onChange={() => {
                      const next = new Set(props.selected);
                      if (next.has(c.code)) next.delete(c.code);
                      else next.add(c.code);
                      props.onChange(next);
                    }}
                  />
                  <span className="truncate" title={c.code}>
                    {PERM_LABELS[c.code] ?? c.code}
                  </span>
                  <span className="ml-auto shrink-0 font-mono text-[10px] text-[var(--muted)]">{c.code}</span>
                  {c.scope === 'team' && props.scopes.includes('tenant') ? (
                    <Icon name="shield" size={12} className="shrink-0 text-[var(--muted)]" />
                  ) : null}
                </label>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}
