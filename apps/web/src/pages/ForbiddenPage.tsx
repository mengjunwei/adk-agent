// 403 专用页（cortex 模式 6 异常态 / org-permission-frontend-design.md:117/125）：
// 无权限文案 + 回首页。路由级守卫（RequirePermRoute）在「码源已下发但无码」时渲染本页；
// 码源未下发（引擎未装配）已在 usePerm().can 内 fail-open 放行，不会到达此处。
import { Link } from 'react-router';

export function ForbiddenPage() {
  return (
    <div
      className="flex h-full flex-col items-center justify-center gap-3 px-6"
      data-testid="forbidden-page"
    >
      <span className="rounded border border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] px-3 py-1 font-mono text-xs text-[var(--error)]">
        403
      </span>
      <h2 className="text-lg font-semibold text-[var(--text-h)]">无权限访问</h2>
      <p className="max-w-md text-center text-sm leading-normal text-[var(--muted)]">
        当前账号没有访问此页面的权限；如需开通，请联系管理员分配对应角色。
      </p>
      <Link to="/" className="btn-primary mt-2">
        返回首页
      </Link>
    </div>
  );
}
