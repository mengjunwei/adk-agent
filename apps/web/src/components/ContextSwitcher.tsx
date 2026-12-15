// 工作区切换器（批5-3 单一下拉 → P2-13 形态修正：侧栏工作区 pill）。
// 去表单化：antd Select 交互内核保留（分组选择面板/单飞不变），触发器换皮为
// 「无边框 pill」——主文案=团队名，副文案=租户名小字灰阶，右置 chevron，hover 出底色；
// 废除「租户 / 团队」斜杠拼串（面板内改为租户名分组、组下团队名）。
// 选项域不变：租户×团队 对 + 无团队租户（tenant: 前缀切租户）。
// 数据源 me.tenants / me.teams（GET /api/auth/me）；跨租户切换走 setTenant（current_team
// 跟随，meStore 内处理）；无租户上下文时不渲染。
import { Select } from 'antd';
import { usePerm } from '@/auth/meStore';

function ChevronDown() {
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="m6 9 6 6 6-6" />
    </svg>
  );
}

export function ContextSwitcher() {
  const { me, currentTenant, currentTeam, setTenant, setTeam } = usePerm();
  if (me == null || me.tenants.length === 0) return null;

  // 分组面板：组头=租户名，组下=团队名；无团队租户单列「（暂无团队）」可选切租户
  const groupOptions = me.tenants.map((t) => {
    const teams = me.teams.filter((tm) => tm.tenantId === t.id);
    return {
      label: t.name,
      options:
        teams.length > 0
          ? teams.map((tm) => ({ value: tm.id, label: tm.name }))
          : [{ value: `tenant:${t.id}`, label: `${t.name}（暂无团队）` }],
    };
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
        className="sb-ws-select w-full"
        variant="borderless"
        virtual={false}
        placeholder="选择工作区"
        value={currentTeam?.id ?? undefined}
        onChange={switchTo}
        suffixIcon={<ChevronDown />}
        // 触发器换皮（P2-13 极简收口）：主文案=团队名；租户名副行仅多租户时显示
        // （单租户租户名无信息量——owner 裁定「一行干净的默认团队」）
        labelRender={({ value }) => {
          const multiTenant = me.tenants.length > 1;
          if (typeof value === 'string' && value.startsWith('tenant:')) {
            const t = me.tenants.find((x) => x.id === value.slice('tenant:'.length));
            return (
              <span className="sb-ws-pill-label">
                <span className="sb-ws-name">{t?.name ?? '选择工作区'}</span>
                {multiTenant && t != null ? <span className="sb-ws-tenant">当前租户</span> : null}
              </span>
            );
          }
          const team = me.teams.find((tm) => tm.id === value);
          const tenant = team != null ? me.tenants.find((t) => t.id === team.tenantId) : currentTenant;
          return (
            <span className="sb-ws-pill-label">
              <span className="sb-ws-name">{team?.name ?? '选择工作区'}</span>
              {multiTenant && tenant != null ? <span className="sb-ws-tenant">{tenant.name}</span> : null}
            </span>
          );
        }}
        options={groupOptions}
      />
      {currentTeam == null && teamsOfTenant.length === 0 ? (
        <div className="sb-orgctx-empty" title="当前租户暂无团队">
          暂无团队
        </div>
      ) : null}
    </div>
  );
}
