// 能力管理（Skill/MCP/插件三页并一——cortex 形态借面：单页聚合 tab）：本页只做
// 组织，不重做页面——原三页原样内嵌（各自页头/门控/数据面不动）；tab 状态同步
// ?tab=（刷新/分享保持所在 tab）；三页常挂 + display 切换不卸载（cortex KeepAlive
// 同义——跨 tab 保留各页列表/筛选/弹窗状态）。
// 门控：permAny 任一命中（skill:read ∨ mcp:read ∨ skill:manage，cortex route
// perm 数组同款语义）即入页；页内 tab 无码者由各页自身接口 fail-closed 兜底。
// 路由（item 45 FE-5 平路径化）：本页挂 /capabilities（路径无 teamId 参）；旧
// /teams/:teamId/{capabilities,skills,mcp-servers,plugins} 经 redirect 保深链
// （CapabilitiesLegacyRedirect / CapabilitiesRedirect——站内外旧链接不断）。
import type { ReactElement } from 'react';
import { Navigate, useLocation, useSearchParams } from 'react-router';
import { Tabs } from 'antd';
import { useMe, usePerm } from '@/auth/meStore';
import { ForbiddenPage } from '@/pages/ForbiddenPage';
import { McpServersPage } from '@/pages/team/McpServersPage';
import { PluginsPage } from '@/pages/team/PluginsPage';
import { SkillsPage } from '@/pages/team/SkillsPage';

/** 任一命中即入页的码面（cortex route perm 数组同款；与 menus.ts permAny 同源口径） */
const CAPABILITY_CODES = ['skill:read', 'mcp:read', 'skill:manage'];

const TAB_KEYS = ['skills', 'mcp', 'plugins'] as const;
type TabKey = (typeof TAB_KEYS)[number];

const TAB_ITEMS: Array<{ key: TabKey; label: string }> = [
  { key: 'skills', label: 'Skill' },
  { key: 'mcp', label: 'MCP' },
  { key: 'plugins', label: '插件' },
];

const TAB_PAGE: Record<TabKey, ReactElement> = {
  skills: <SkillsPage />,
  mcp: <McpServersPage />,
  plugins: <PluginsPage />,
};

function tabOf(query: string | null): TabKey {
  return TAB_KEYS.includes(query as TabKey) ? (query as TabKey) : 'skills';
}

/** 旧能力三路由重定向（深链保活）：/skills→/capabilities 默认首 tab；
 * /mcp-servers、/plugins 带 ?tab=（FE-5 平路径化后目标路径无 teamId 参）。 */
export function CapabilitiesRedirect(props: { tab: TabKey }) {
  const suffix = props.tab === 'skills' ? '' : `?tab=${props.tab}`;
  return <Navigate to={`/capabilities${suffix}`} replace />;
}

/** 旧能力直链重定向（深链保活）：/teams/:teamId/capabilities[?tab=…] →
 * /capabilities 原样携带 query（tab 状态不丢）。 */
export function CapabilitiesLegacyRedirect() {
  const { search } = useLocation();
  return <Navigate to={`/capabilities${search}`} replace />;
}

export function CapabilitiesPage() {
  const { canAnyTeam } = usePerm();
  const { me, loading } = useMe();
  const [params, setParams] = useSearchParams();
  const active = tabOf(params.get('tab'));

  // 装载中不判定（RequirePermRoute 同款——避免误落 403 页闪现）
  if (me == null && loading) return null;
  // 入页门控（item 45 FE-3 收口）：任一团队持任一码并集（canAnyTeamPerm 单源，
  // 与 menus.ts 团队域节点/路由守卫同判），不再锚 currentTeam
  if (!canAnyTeam(CAPABILITY_CODES)) return <ForbiddenPage />;

  return (
    <div className="flex h-full flex-col">
      <div className="cap-tabs">
        <Tabs
          activeKey={active}
          onChange={(key) => {
            // tab 状态同步到 query（刷新/分享保持；replace 不灌历史栈）
            setParams(key === 'skills' ? {} : { tab: key }, { replace: true });
          }}
          items={TAB_ITEMS.map((t) => ({ key: t.key, label: t.label }))}
        />
      </div>
      {/* 三页齐挂 + display 切换（cortex KeepAlive 同义）：跨 tab 保留各页列表/筛选/
          弹窗状态；聚合列表端点均单查廉价，挂载期齐拉代价可忽略。React 无 KeepAlive
          内建，display:none 隐藏不卸载即等价语义（内联 style——jsdom 类名样式不可算，
          测试以 toBeVisible 锚定切换） */}
      <div className="flex min-h-0 flex-1 flex-col">
        {TAB_KEYS.map((k) => (
          <div
            key={k}
            className="flex min-h-0 flex-1 flex-col"
            style={{ display: k === active ? 'flex' : 'none' }}
          >
            {TAB_PAGE[k]}
          </div>
        ))}
      </div>
    </div>
  );
}
