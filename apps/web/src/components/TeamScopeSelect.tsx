// GLOBALVIEW 过渡兜底：ContextSwitcher（侧栏工作区 pill）退役后，团队域页
// （Skill/MCP/Providers——二期聚合接入前仍锚 currentTeam）的团队切换入口。
// 单团队零负担隐藏（owner 裁定数据驱动显隐同口径）；多团队渲染于页头，
// 切换即 setTeam（meStore 持久化 + 归一链兜底回落）。跨租户团队以
// 「租户 / 团队」展示防同名歧义。二期三页聚合接入后随归属列显隐口径收敛。
import { Select } from 'antd';
import { usePerm } from '@/auth/meStore';

export function TeamScopeSelect() {
  const { me, currentTenant, currentTeam, setTenant, setTeam } = usePerm();
  const teams = me?.teams ?? [];
  if (teams.length <= 1) return null;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  return (
    <Select
      size="small"
      variant="borderless"
      aria-label="切换团队"
      data-testid="team-scope-select"
      style={{ minWidth: 160, maxWidth: 260 }}
      value={currentTeam?.id}
      options={teams.map((t) => ({
        value: t.id,
        label: multiTenant ? `${t.tenantName} / ${t.name}` : t.name,
      }))}
      onChange={(v: string) => {
        // 跨租户团队先切租户（meStore 团队跟随语义：current_team 必挂当前租户下，
        // 直接 setTeam 异租户团队会被归一回本租户首团队），再精确落团队
        const t = teams.find((x) => x.id === v);
        if (!t) return;
        if (currentTenant && t.tenantId !== currentTenant.id) setTenant(t.tenantId);
        setTeam(v);
      }}
    />
  );
}
