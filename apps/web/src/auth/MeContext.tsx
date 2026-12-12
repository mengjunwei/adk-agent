// me 装载 Provider（A1 Task 5.1）：应用壳外层挂载即拉取 /api/auth/me。
// 登录/配对成功路径各自再调 fetchMe（登录前 token 缺席，此处跳过不报错）。
import { useEffect, type ReactNode } from 'react';
import { useApi } from '@/api/context';
import { fetchMe } from '@/auth/meStore';
import { tokenStore } from '@/auth/tokenStore';

export function MeProvider(props: { children: ReactNode }) {
  const client = useApi();
  useEffect(() => {
    // 挂载时已有 token（页面刷新）才拉；未登录由登录成功路径触发
    if (tokenStore.accessToken !== null) void fetchMe(client);
  }, [client]);
  return <>{props.children}</>;
}
