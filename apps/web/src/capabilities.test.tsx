import { render, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CapabilitiesProvider, hasCapability, useCapabilities } from '@/capabilities';
import { ApiClient } from '@/api/client';
import type { CapabilityReport } from '@/api/types';

describe('hasCapability', () => {
  const report: CapabilityReport = {
    status: 'ok',
    version: '0.1.0',
    capabilities: ['agent', 'auth', 'attachments'],
  };
  it('能力在清单中返回 true', () => {
    expect(hasCapability(report, 'attachments')).toBe(true);
  });
  it('能力不在清单或报告为 null 返回 false（不可见）', () => {
    expect(hasCapability(report, 'mcp')).toBe(false);
    expect(hasCapability(null, 'attachments')).toBe(false);
  });
});

describe('CapabilitiesProvider', () => {
  it('启动探测一次并下发报告', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response(
        '{"code":0,"message":"ok","data":{"status":"ok","version":"0.1.0","capabilities":["agent"]}}',
        {
          status: 200,
        },
      ),
    );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    let seen: CapabilityReport | null = { status: '', version: '', capabilities: [] };
    function Reader() {
      seen = useCapabilities();
      return null;
    }
    render(
      <CapabilitiesProvider client={client}>
        <Reader />
      </CapabilitiesProvider>,
    );
    await waitFor(() => expect(seen?.capabilities).toContain('agent'));
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});
