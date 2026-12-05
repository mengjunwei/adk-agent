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
  return report?.capabilities.includes(name) ?? false;
}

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
