// 权限守卫（A1 Task 5.1）：区块按权限码门控，无码渲染 null。
// 菜单可见性走 menus.ts 注册表；本组件负责页内区块的同一判定语义。
// item 45 FE-3：团队域聚合守卫 permAny（任一团队持码并集 ∪ 平台管理员 ∪ fail-open，
// canAnyTeamPerm 同源单判）——聚合读面页头/区块写钮不系 currentTeam（与 menus.ts
// 团队域节点同款语义，三链同批收口防半态）；与 code+scope 形态二选一（平台/租户
// 域仍用 code+scope；FE-6 起 team scope 亦走并集判码）。
import type { ReactElement, ReactNode } from 'react';
import { usePerm, type PermScopeName } from '@/auth/meStore';

export function RequirePerm(
  props: { children: ReactNode } & (
    { code: string; scope: PermScopeName } | { permAny: ReadonlyArray<string> }
  ),
): ReactElement | null {
  const { can, canAnyTeam } = usePerm();
  const ok = 'permAny' in props ? canAnyTeam(props.permAny) : can(props.code, props.scope);
  if (!ok) return null;
  return <>{props.children}</>;
}
