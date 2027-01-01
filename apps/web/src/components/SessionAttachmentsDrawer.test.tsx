// 会话附件抽屉单测（item 316 G7 F-4 / T-6）：打开首拉 S2 端点、列表卡呈现
// （协作 Tag/来源会话）、类型筛选、游标加载更多、空态、错误重试、refreshSeq
// （artifact_created / run_finished）刷新重拉、关闭态不请求。
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App as AntdApp, ConfigProvider } from 'antd';
import { SessionAttachmentsDrawer } from '@/components/SessionAttachmentsDrawer';
import { ApiClientProvider } from '@/api/context';
import type { ApiClient, ListSessionAttachmentsQuery } from '@/api/client';
import type { AttachmentDto, Page } from '@/api/types';
import { FeedbackBinder } from '@/feedback';
import { clickWhenReady, makeMeFixture, resetMe, setupMe } from '@/test/tenantTeamTestHarness';

/** antd Select 点选（aria-label 同时落 wrapper 与 input——按 wrapper 定位唯一节点） */
async function pickOption(label: string, optionText: string): Promise<void> {
  const root = document.querySelector(`.ant-select[aria-label="${label}"]`);
  if (!root) throw new Error(`未找到 Select：${label}`);
  fireEvent.mouseDown(root.querySelector('.ant-select-selector')!);
  const option = await screen.findByText(
    optionText,
    { selector: '.ant-select-item-option-content' },
    { timeout: 3000 },
  );
  fireEvent.click(option.closest('.ant-select-item-option') ?? option);
}

function att(over: Partial<AttachmentDto> = {}): AttachmentDto {
  return {
    id: 'sa-1',
    kind: 3,
    mime: 'application/octet-stream',
    size: BigInt(1024),
    filename: 'session-note.txt',
    digest: 'd',
    createdAt: '2026-12-31T10:00:00Z',
    tenantId: 't-1',
    teamId: 'tm-1',
    sessionId: 's-1',
    sessionTitle: '测试会话',
    origin: 1,
    ownerUserId: 'u-1',
    contextSessionId: null,
    contextSessionTitle: null,
    ...over,
  };
}

function page<T>(items: T[], nextCursor: string | null = null): Page<T> {
  return { items, nextCursor };
}

function makeApi(
  handler: (q: ListSessionAttachmentsQuery, call: number) => Promise<Page<AttachmentDto>>,
) {
  let call = 0;
  const listSessionAttachments = vi.fn(
    async (_sessionId: string, q: ListSessionAttachmentsQuery = {}) => {
      call += 1;
      return handler(q, call);
    },
  );
  const client = { listSessionAttachments } as unknown as ApiClient;
  return { client, listSessionAttachments };
}

function renderDrawer(
  client: ApiClient,
  props: { open: boolean; refreshSeq?: number; onClose?: () => void },
) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <SessionAttachmentsDrawer
              open={props.open}
              sessionId="s-1"
              refreshSeq={props.refreshSeq ?? 0}
              onClose={props.onClose ?? (() => {})}
            />
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('SessionAttachmentsDrawer（F-4 会话附件抽屉）', () => {
  it('关闭态不发起请求', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client, listSessionAttachments } = makeApi(async () => page<AttachmentDto>([]));
    renderDrawer(client, { open: false });
    await waitFor(() =>
      expect(screen.queryByTestId('chat-attachments-drawer')).not.toBeInTheDocument(),
    );
    expect(listSessionAttachments).not.toHaveBeenCalled();
  });

  it('打开首拉 GET /api/sessions/{id}/attachments（limit=40）→ 列表卡（协作 Tag/来源会话）+ 加载更多', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    const { client, listSessionAttachments } = makeApi(async (q) => {
      if (!q.before) {
        return page(
          [
            att({ id: 'sa-own', filename: 'own.txt', ownerUserId: 'u-1' }),
            att({
              id: 'sa-collab',
              filename: 'collab.pdf',
              mime: 'application/pdf',
              kind: 2,
              ownerUserId: 'u-2',
            }),
          ],
          'cur-1',
        );
      }
      return page([att({ id: 'sa-more', filename: 'more.zip', ownerUserId: 'u-1' })]);
    });
    renderDrawer(client, { open: true });
    expect(await screen.findByText('own.txt')).toBeInTheDocument();
    expect(listSessionAttachments).toHaveBeenCalledWith('s-1', { limit: 40 });
    expect(screen.getByTestId('chat-attachments-drawer')).toBeInTheDocument();
    expect(screen.getByText('collab.pdf')).toBeInTheDocument();
    // 协作 Tag 只挂在 owner≠me 的行
    expect(screen.getAllByTestId('attachment-collab-tag')).toHaveLength(1);
    expect(screen.getByTestId('attachment-collab-tag')).toHaveTextContent('协作可见');
    expect(screen.getAllByTestId('attachment-source-session')).toHaveLength(2);
    expect(screen.getByTestId('chat-attachments-count')).toHaveTextContent('已加载 2 项');
    await clickWhenReady(() => screen.getByTestId('chat-attachments-load-more'));
    expect(await screen.findByText('more.zip')).toBeInTheDocument();
    expect(listSessionAttachments).toHaveBeenLastCalledWith('s-1', { before: 'cur-1', limit: 40 });
    expect(screen.getByTestId('chat-attachments-all-loaded')).toBeInTheDocument();
  });

  it('空态：本会话还没有附件或产物', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client } = makeApi(async () => page<AttachmentDto>([]));
    renderDrawer(client, { open: true });
    expect(await screen.findByTestId('chat-attachments-empty')).toBeInTheDocument();
    expect(screen.getByText('本会话还没有附件或产物')).toBeInTheDocument();
  });

  it('错误态可重试；类型筛选以 kind 透传', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    let fail = true;
    const { client, listSessionAttachments } = makeApi(async (q) => {
      if (q.kind === undefined && fail) throw new Error('会话附件 500');
      if (q.kind === 1)
        return page([att({ id: 'sa-img', kind: 1, mime: 'image/png', filename: 'pic.png' })]);
      return page([att({ id: 'sa-ok', filename: 'ok.txt' })]);
    });
    renderDrawer(client, { open: true });
    expect(await screen.findByText('会话附件 500')).toBeInTheDocument();
    fail = false;
    await clickWhenReady(() => screen.getByTestId('chat-attachments-retry'));
    expect(await screen.findByText('ok.txt')).toBeInTheDocument();
    await pickOption('按类型筛选', '图片');
    await waitFor(() =>
      expect(listSessionAttachments).toHaveBeenLastCalledWith('s-1', { kind: 1, limit: 40 }),
    );
    expect(await screen.findByText('pic.png')).toBeInTheDocument();
  });

  it('refreshSeq 递增（artifact_created / run_finished）→ 抽屉开启时重拉第一页', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    let round = 0;
    const { client, listSessionAttachments } = makeApi(async () => {
      round += 1;
      return page([att({ id: `sa-r${round}`, filename: `round-${round}.txt` })]);
    });
    const { rerender } = renderDrawer(client, { open: true, refreshSeq: 0 });
    expect(await screen.findByText('round-1.txt')).toBeInTheDocument();
    expect(listSessionAttachments).toHaveBeenCalledTimes(1);
    const wrapped = (
      <ApiClientProvider client={client}>
        <MemoryRouter>
          <ConfigProvider autoInsertSpaceInButton={false}>
            <AntdApp>
              <FeedbackBinder />
              <SessionAttachmentsDrawer open sessionId="s-1" refreshSeq={1} onClose={() => {}} />
            </AntdApp>
          </ConfigProvider>
        </MemoryRouter>
      </ApiClientProvider>
    );
    rerender(wrapped);
    expect(await screen.findByText('round-2.txt')).toBeInTheDocument();
    expect(listSessionAttachments).toHaveBeenCalledTimes(2);
  });
});
