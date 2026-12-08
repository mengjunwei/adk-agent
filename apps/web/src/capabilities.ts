// 能力探测（设计 §4.1）：health capabilities 是入口显隐的第一判定源。
import {
  createContext,
  createElement,
  useContext,
  useEffect,
  useState,
  type ReactNode,
} from 'react';
import type { ApiClient } from '@/api/client';
import type { CapabilityReport } from '@/api/types';

export async function fetchCapabilityReport(client: ApiClient): Promise<CapabilityReport | null> {
  try {
    // health 无鉴权；auth:false 避免 401 触发无谓 refresh
    return await client.httpFetch<CapabilityReport>('/api/health', { auth: false });
  } catch {
    return null;
  }
}

export function hasCapability(report: CapabilityReport | null, name: string): boolean {
  // capabilities 数组也要可选链：health 响应缺字段/非 JSON 时 report.capabilities
  // 为 undefined，可选链只保护到 report 一层（真机白屏实证——缺字段即整树崩）
  return report?.capabilities?.includes(name) ?? false;
}

// goal 无人值守能力位（协议 v2，与 wire::CAPABILITY_GOAL 同名对齐）：goal 状态卡
// 挂载与 GET 回读的第一判定源（health 是能力探针——enabled 且装配成功才上报，
// 降级装配不上报，前端据此收敛请求面）
export const CAPABILITY_GOAL = 'goal';

// 子代理能力位（协议 v4，与 wire::CAPABILITY_SUBAGENT 同名对齐）：子代理状态卡
// 挂载与 GET 回读的第一判定源（同 goal 口径——kill switch enabled=false 时
// capabilities 零上报，前端不挂卡不回读）
export const CAPABILITY_SUBAGENT = 'subagent';

const capabilitiesContext = createContext<CapabilityReport | null>(null);

export function CapabilitiesProvider(props: { client: ApiClient; children: ReactNode }) {
  const [report, setReport] = useState<CapabilityReport | null>(null);
  useEffect(() => {
    let alive = true;
    void fetchCapabilityReport(props.client).then((r) => {
      if (alive) setReport(r);
    });
    return () => {
      alive = false;
    };
  }, [props.client]);
  return createElement(capabilitiesContext.Provider, { value: report }, props.children);
}

export function useCapabilities(): CapabilityReport | null {
  return useContext(capabilitiesContext);
}
