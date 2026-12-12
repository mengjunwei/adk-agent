// ApiClient 的 React 注入点：生产经 <ApiClientProvider> 注入真实实例（main.tsx 装配），
// 测试注入 mock 实例（页面测试复用）。
import { createContext, createElement, useContext, type ReactNode } from 'react';
import { ApiClient } from '@/api/client';

// 注入点模块同域再导出：页面/测试统一从此拿 ApiClient 类型（client 实现不外漏）
export { ApiClient };

export const apiClientContext = createContext<ApiClient | null>(null);

export function ApiClientProvider(props: { client: ApiClient; children: ReactNode }) {
  return createElement(apiClientContext.Provider, { value: props.client }, props.children);
}

export function useApi(): ApiClient {
  const client = useContext(apiClientContext);
  if (!client) throw new Error('ApiClient 未注入：缺少 ApiClientProvider');
  return client;
}
