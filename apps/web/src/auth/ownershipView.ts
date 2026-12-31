// 归属标注判定件（item 45 FE-1 单源化）：三档判定矩阵与行内 join 的唯一实现。
// 数据源 = GET /api/auth/me 的 me 投影（useMe）；此前 12 页各自内联复制同一语义
// （Sessions/Projects/Providers/Skills/McpServers/Plugins/Schedules/AuditLogs/
// Roles/Rules 全套 + Teams/TeamMembers 旗标），本件收口后页面只消费 useOwnershipView。
// 行为约束：纯抽取零行为变化——三档矩阵（design.md §3.2）与 '—' 约定（§3.3）不变：
// 档① 单团队单租户双旗标皆隐（不变量：多租户 ⟹ 至少两团队）；档② 单租户多团队
// 显团队隐租户；档③ 多租户显租户+团队。'—' 统一语义 = 标注不可解析（join 不中 /
// id 空），不区分原因（防探测口径，不向用户泄露越界行归属）。
// 口径登记（item 45 BE-2 / D-2，owner 拍板维持现状）：sessions 聚合跨团队 grant 臂
// 行 teamId 可能 ∉ me.teams——经本文件 join 不中回 '—'，聚合端点不回填
// teamName/tenantName（避免 DTO 扩字段与 PROTOCOL_VERSION bump；design.md §3.3/§5）。
import { useCallback } from 'react';
import { useMe, type Me } from '@/auth/meStore';

/** 标注不可解析占位（'—' 约定） */
const DASH = '—';

/** 行内 teamId → 团队名（me.teams join 不中 / id 空 → '—'）。 */
export function resolveTeamName(me: Me | null, id: string | null | undefined): string {
  return me?.teams.find((t) => t.id === id)?.name ?? DASH;
}

/** 行内 teamId → 所属租户名（SessionDto 等只带 teamId 的行：经 me.teams[].tenantName
 * 投影；join 不中 / id 空 → '—'）。 */
export function resolveTenantNameByTeam(me: Me | null, id: string | null | undefined): string {
  return me?.teams.find((t) => t.id === id)?.tenantName ?? DASH;
}

/** 行内 tenantId → 租户名（ProjectDto/TeamDto 行自带 tenantId 的面用：me.tenants 直
 * join，回落 me.teams 反查 tenantName；join 不中 / id 空 → '—'）。 */
export function resolveTenantNameById(me: Me | null, id: string | null | undefined): string {
  return (
    me?.tenants.find((t) => t.id === id)?.name ??
    me?.teams.find((t) => t.tenantId === id)?.tenantName ??
    DASH
  );
}

export interface OwnershipView {
  /** me.teams.length > 1（多团队：显团队列） */
  multiTeam: boolean;
  /** me.tenants.length > 1（多租户：显租户列；派生不变量 ⟹ multiTeam 恒真） */
  multiTenant: boolean;
  /** 行内 teamId → 团队名 */
  teamNameOf(id: string | null | undefined): string;
  /** 行内 teamId → 所属租户名（经 me.teams 投影） */
  tenantNameOf(id: string | null | undefined): string;
  /** 行内 tenantId → 租户名（行自带 tenantId 的面用） */
  tenantNameById(id: string | null | undefined): string;
}

/** 归属标注视图钩子：三档判定旗标 + 行内 join 函数（页面唯一消费口）。 */
export function useOwnershipView(): OwnershipView {
  const { me } = useMe();
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const teamNameOf = useCallback((id: string | null | undefined) => resolveTeamName(me, id), [me]);
  const tenantNameOf = useCallback(
    (id: string | null | undefined) => resolveTenantNameByTeam(me, id),
    [me],
  );
  const tenantNameById = useCallback(
    (id: string | null | undefined) => resolveTenantNameById(me, id),
    [me],
  );
  return { multiTeam, multiTenant, teamNameOf, tenantNameOf, tenantNameById };
}
