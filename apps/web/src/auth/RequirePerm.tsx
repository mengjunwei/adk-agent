// 权限守卫（A1 Task 5.1）：路由 / 区块按权限码门控，无码渲染 null。
// 菜单可见性走 menus.ts 注册表；本组件负责路由与页内区块的同一判定语义。
import type { ReactElement, ReactNode } from 'react';
import { usePerm, type PermScopeName } from '@/auth/meStore';

export function RequirePerm(props: {
  code: string;
  scope: PermScopeName;
  children: ReactNode;
}): ReactElement | null {
  const { can } = usePerm();
  if (!can(props.code, props.scope)) return null;
  return <>{props.children}</>;
}
