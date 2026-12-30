// 路由级权限守卫（cortex 模式 6，与 RequirePerm 同源判定、异形态）：
// - me 装载中（loading 且无 me）→ 不判定（null 一瞬，避免误落 403 页闪现）；
// - 码源未下发（引擎未装配）→ can / canAnyTeam 已 fail-open 放行，此处不可达；
// - 码源已下发但无码 → 渲染 ForbiddenPage（403 专用页，非空白）；
// 区块级门控继续用 RequirePerm（无码渲染 null 隐藏），二者分工：
// 路由=整页可达性（403 页），区块=功能显隐（null）。
// item 45 FE-3：团队域路由守卫 permAny（任一团队持码并集 ∪ 平台管理员 ∪ fail-open，
// canAnyTeamPerm 同源单判）——聚合读面路由不系 currentTeam（与 menus.ts 团队域
// 节点同款语义，三链同批收口防半态）；与 code+scope 旧形态二选一（旧形态判定链
// 不变：can(code, scope) 锚当前上下文，平台/租户域路由仍用）。
import type { ReactElement, ReactNode } from 'react';
import { useMe, usePerm, type PermScopeName } from '@/auth/meStore';
import { ForbiddenPage } from '@/pages/ForbiddenPage';

export function RequirePermRoute(
  props: { children: ReactNode } & (
    { code: string; scope: PermScopeName } | { permAny: ReadonlyArray<string> }
  ),
): ReactElement {
  const { can, canAnyTeam } = usePerm();
  const { me, loading } = useMe();
  if (me == null && loading) return <>{null}</>;
  const ok = 'permAny' in props ? canAnyTeam(props.permAny) : can(props.code, props.scope);
  if (!ok) return <ForbiddenPage />;
  return <>{props.children}</>;
}
