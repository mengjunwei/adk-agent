import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PairingGate } from '@/pages/PairingGate';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';

afterEach(() => {
  vi.useRealTimers();
});

function clientWith(routes: {
  code?: () => Promise<unknown>;
  login?: (body: unknown) => Promise<unknown>;
}): { client: ApiClient } {
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      if (path === '/api/auth/pairing/code') {
        if (routes.code) return routes.code();
        return { code: '5 8 3 2 0 1'.replace(/ /g, ''), expiresInSecs: 300 };
      }
      if (path === '/api/auth/pairing/login') {
        if (routes.login) return routes.login(init?.json);
        return { accessToken: 'pa', refreshToken: 'pr' };
      }
      return null;
    }),
  } as unknown as ApiClient;
  return { client };
}

function renderGate(client: ApiClient, onPaired: () => void) {
  return render(
    <ApiClientProvider client={client}>
      <PairingGate onPaired={onPaired} />
    </ApiClientProvider>,
  );
}

describe('PairingGate 桌面首访配对', () => {
  it('获取并展示 6 位码，随后自动免密登录保存 token 并回调', async () => {
    const { client } = clientWith({});
    const onPaired = vi.fn();
    renderGate(client, onPaired);
    await waitFor(() => expect(screen.getByText('583201')).toBeInTheDocument());
    await waitFor(() => expect(onPaired).toHaveBeenCalledTimes(1));
    expect(tokenStore.accessToken).toBe('pa');
  });

  it('码获取或登录失败后 3s 自动重试并成功', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let codeFails = true;
    const { client } = clientWith({
      code: () => {
        if (codeFails) {
          codeFails = false;
          throw new Error('not ready');
        }
        return Promise.resolve({ code: '111222', expiresInSecs: 300 });
      },
    });
    const onPaired = vi.fn();
    renderGate(client, onPaired);
    await waitFor(() => expect(screen.getByText(/配对失败/)).toBeInTheDocument());
    await vi.advanceTimersByTimeAsync(3500);
    await waitFor(() => expect(screen.getByText('111222')).toBeInTheDocument());
    await waitFor(() => expect(onPaired).toHaveBeenCalledTimes(1));
  });
});
