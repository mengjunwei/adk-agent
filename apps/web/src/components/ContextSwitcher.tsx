// 工作区切换器（批5-3 重设计：原租户/团队两个大框 → 单一紧凑下拉）。
// 选项 = 租户×团队 对（label「租户 / 团队」）+ 无团队租户（「租户（暂无团队）」，可选以切租户）。
// 数据源 me.tenants / me.teams（GET /api/auth/me）；跨租户切换走 setTenant（current_team
// 跟随，meStore 内处理）；无租户上下文时不渲染。
import { Select } from 'antd';
import { usePerm } from '@/auth/meStore';

export function ContextSwitcher() {
  const { me, currentTenant, currentTeam, setTenant, setTeam } = usePerm();
  if (me == null || me.tenants.length === 0) return null;

  // 选项：有团队的租户展开为「租户 / 团队」对；无团队租户整项可选（切租户用）
  const options = me.tenants.flatMap((t) => {
    const teams = me.teams.filter((tm) => tm.tenantId === t.id);
    if (teams.length === 0) {
      return [{ value: `tenant:${t.id}`, label: `${t.name}（暂无团队）` }];
    }
    return teams.map((tm) => ({ value: tm.id, label: `${t.name} / ${tm.name}` }));
  });

  const switchTo = (value: string) => {
    if (value.startsWith('tenant:')) {
      setTenant(value.slice('tenant:'.length));
      return;
    }
    const team = me.teams.find((tm) => tm.id === value);
    if (team == null) return;
    if (team.tenantId !== currentTenant?.id) setTenant(team.tenantId);
    else setTeam(value);
  };

  const teamsOfTenant = currentTenant == null ? [] : me.teams.filter((t) => t.tenantId === currentTenant.id);

  return (
    <div className="sb-orgctx" data-testid="context-switcher">
      <Select
        aria-label="工作区"
        className="w-full"
        virtual={false}
        placeholder="选择工作区"
        value={currentTeam?.id ?? undefined}
        onChange={switchTo}
        options={options}
      />
      {currentTeam == null && teamsOfTenant.length === 0 ? (
        <div className="sb-orgctx-empty" title="当前租户暂无团队">
          暂无团队
        </div>
      ) : null}
    </div>
  );
}
