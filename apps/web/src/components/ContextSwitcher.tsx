// 租户 / 团队切换器（A1 Task 5.1 / spec §7）：嵌侧栏头部下方。
// 数据源 me.tenants / me.teams（GET /api/auth/me）；切租户后 current_team 跟随
// （meStore.setTenant 内处理）；只有一个选项时也照常显示；无租户上下文
// （MeDto 未落地或用户不属于任何租户）时不渲染。
import { usePerm } from '@/auth/meStore';

export function ContextSwitcher() {
  const { me, currentTenant, currentTeam, setTenant, setTeam } = usePerm();
  if (me == null || me.tenants.length === 0) return null;
  const teamsOfTenant = currentTenant == null ? [] : me.teams.filter((t) => t.tenantId === currentTenant.id);
  return (
    <div className="sb-orgctx" data-testid="context-switcher">
      <select
        aria-label="当前租户"
        className="sb-orgctx-select"
        value={currentTenant?.id ?? ''}
        onChange={(e) => setTenant(e.target.value)}
      >
        {me.tenants.map((t) => (
          <option key={t.id} value={t.id}>
            {t.name}
          </option>
        ))}
      </select>
      {teamsOfTenant.length > 0 ? (
        <select
          aria-label="当前团队"
          className="sb-orgctx-select"
          value={currentTeam?.id ?? ''}
          onChange={(e) => setTeam(e.target.value)}
        >
          {teamsOfTenant.map((t) => (
            <option key={t.id} value={t.id}>
              {t.name}
            </option>
          ))}
        </select>
      ) : (
        <div className="sb-orgctx-empty" title="当前租户暂无团队">
          暂无团队
        </div>
      )}
    </div>
  );
}
