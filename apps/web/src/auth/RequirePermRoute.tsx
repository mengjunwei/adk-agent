// 路由级权限守卫（cortex 模式 6，与 RequirePerm 同源判定、异形态）：
// - 码源未下发（引擎未装配）→ usePerm().can 已 fail-open 放行，此处不可达；
// - 码源已下发但无码 → 渲染 ForbiddenPage（403 专用页，非空白）；
// 区块级门控继续用 RequirePerm（无码渲染 null 隐藏），二者分工：
// 路由=整页可达性（403 页），区块=功能显隐（null）。
import type { ReactElement, ReactNode } from 'react';
import { usePerm, type PermScopeName } from '@/auth/meStore';
import { ForbiddenPage } from '@/pages/ForbiddenPage';

export function RequirePermRoute(props: {
  code: string;
  scope: PermScopeName;
  children: ReactNode;
}): ReactElement {
  const { can } = usePerm();
  if (!can(props.code, props.scope)) return <ForbiddenPage />;
  return <>{props.children}</>;
}
