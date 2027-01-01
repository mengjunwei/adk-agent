// 附件库页单测（item 316 G7 F-2 / T-6）：加载渲染（网格/列表）、协作 Tag、
// 来源会话跳转（含 contextSessionId 回落）、过滤参数透传、加载更多游标、空态
// 两态、错误重试、删除确认（明示会话卡降级）、三档归属列、非图不预取。
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { App as AntdApp, ConfigProvider } from 'antd';
import { AttachmentsPage } from '@/pages/AttachmentsPage';
import { ApiClientProvider } from '@/api/context';
import type { ApiClient, ListAttachmentsQuery } from '@/api/client';
import type { AttachmentDto, Page, SessionDto } from '@/api/types';
import { FeedbackBinder } from '@/feedback';
import {
  clickWhenReady,
  makeMeFixture,
  makeMultiTenantMe,
  resetMe,
  setupMe,
} from '@/test/tenantTeamTestHarness';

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
    id: 'a-1',
    kind: 3,
    mime: 'application/octet-stream',
    size: BigInt(2048),
    filename: 'note.txt',
    digest: 'd',
    createdAt: '2026-12-31T10:00:00Z',
    tenantId: 't-1',
    teamId: 'tm-1',
    sessionId: 's-1',
    sessionTitle: '画图会话',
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

interface ApiHandlers {
  listAttachments?: (q: ListAttachmentsQuery, call: number) => Promise<Page<AttachmentDto>>;
  listAllSessions?: () => Promise<Page<SessionDto>>;
  deleteFile?: (id: string) => Promise<void>;
}

function makeApi(h: ApiHandlers = {}) {
  let call = 0;
  const listAttachments = vi.fn(async (q: ListAttachmentsQuery = {}) => {
    call += 1;
    if (h.listAttachments) return h.listAttachments(q, call);
    return page<AttachmentDto>([]);
  });
  const listAllSessions = vi.fn(async () =>
    h.listAllSessions ? h.listAllSessions() : page<SessionDto>([]),
  );
  const deleteFile = vi.fn(async (id: string) => {
    if (h.deleteFile) await h.deleteFile(id);
  });
  const client = { listAttachments, listAllSessions, deleteFile } as unknown as ApiClient;
  return { client, listAttachments, listAllSessions, deleteFile };
}

function renderPage(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/attachments']}>
        <ConfigProvider autoInsertSpaceInButton={false}>
          <AntdApp>
            <FeedbackBinder />
            <Routes>
              <Route path="/attachments" element={<AttachmentsPage />} />
              <Route path="/sessions" element={<div>会话列表页</div>} />
              <Route path="/sessions/:id" element={<div>聊天页</div>} />
              <Route path="/" element={<div>主页</div>} />
            </Routes>
          </AntdApp>
        </ConfigProvider>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

const blobResponse = () =>
  ({
    ok: true,
    headers: new Headers(),
    blob: () => Promise.resolve(new Blob(['img'], { type: 'image/png' })),
  }) as unknown as Response;

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('AttachmentsPage 加载与网格呈现', () => {
  it('首屏拉取 GET /api/attachments（limit=40）→ 网格卡：协作 Tag / 我的 / 来源 Tag / 来源会话（contextSession 回落）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const fetchMock = vi.fn().mockResolvedValue(blobResponse());
    vi.stubGlobal('fetch', fetchMock);
    const { client, listAttachments } = makeApi({
      listAttachments: async () =>
        page([
          att({
            id: 'a-img-1',
            kind: 1,
            mime: 'image/png',
            filename: 'photo.png',
            ownerUserId: 'u-1',
            origin: 1,
          }),
          att({
            id: 'a-pdf-1',
            kind: 2,
            mime: 'application/pdf',
            filename: 'report.pdf',
            ownerUserId: 'u-2',
            sessionId: null,
            sessionTitle: null,
            contextSessionId: 's-ctx-1',
            contextSessionTitle: '协作会话',
            origin: 2,
          }),
        ]),
    });
    renderPage(client);
    expect(await screen.findByText('photo.png')).toBeInTheDocument();
    expect(screen.getByText('report.pdf')).toBeInTheDocument();
    expect(listAttachments).toHaveBeenCalledWith({ limit: 40 });
    expect(screen.getByTestId('attachments-count')).toHaveTextContent('已加载 2 项');
    // 协作 Tag / 我的 Tag（ownerUserId !== me.user.id）
    expect(screen.getAllByTestId('attachment-collab-tag')).toHaveLength(1);
    expect(screen.getAllByTestId('attachment-owner-tag')).toHaveLength(1);
    expect(screen.getByTestId('attachment-collab-tag')).toHaveTextContent('协作可见');
    // 来源 Tag
    const originTags = screen.getAllByTestId('attachment-origin-tag').map((t) => t.textContent);
    expect(originTags).toEqual(expect.arrayContaining(['上传', '视觉产物']));
    // 来源会话：绑定会话 / contextSessionId 回落跳转
    const links = screen.getAllByTestId('attachment-source-session');
    const hrefs = links.map((l) => l.getAttribute('href'));
    expect(hrefs).toEqual(expect.arrayContaining(['/sessions/s-1', '/sessions/s-ctx-1']));
    expect(screen.getByText('协作会话')).toBeInTheDocument();
    // 非图不预取：只对图片 a-img-1 发 /api/files 请求（setupMe 已有 token → 带 Bearer 头）
    await waitFor(() => expect(fetchMock).toHaveBeenCalled());
    expect(fetchMock.mock.calls.map((c) => c[0])).toEqual(['/api/files/a-img-1']);
    // 加载完显示「已显示全部」（nextCursor=null）
    expect(screen.getByTestId('attachments-all-loaded')).toHaveTextContent('已显示全部');
  });

  it('列表视图：点击「列表」切 antd Table（留存 localStorage），三档归属多租户显租户+团队列', async () => {
    await setupMe(makeMultiTenantMe({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    const { client } = makeApi({
      listAttachments: async () =>
        page([
          att({
            id: 'a-multi-1',
            filename: 'multi.bin',
            tenantId: 't-2',
            teamId: 'tm-2',
            ownerUserId: 'u-1',
            sessionId: 's-9',
            sessionTitle: '九号会话',
          }),
        ]),
    });
    renderPage(client);
    expect(await screen.findByText('multi.bin')).toBeInTheDocument();
    fireEvent.click(screen.getByText('列表'));
    const table = await screen.findByTestId('attachments-table');
    expect(localStorage.getItem('adk.attachmentsView')).toBe('list');
    expect(within(table).getByText('团队')).toBeInTheDocument();
    expect(within(table).getByText('租户')).toBeInTheDocument();
    expect(within(table).getByTestId('attachment-team-name')).toHaveTextContent('团队二');
    expect(within(table).getByTestId('attachment-tenant-name')).toHaveTextContent('租户二');
    expect(within(table).getByTestId('attachment-source-session')).toHaveAttribute(
      'href',
      '/sessions/s-9',
    );
  });
});

describe('AttachmentsPage 筛选参数透传', () => {
  it('kind / origin / scope / session_id / q（防抖 250ms）按 snake_case 契约序列化', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client, listAttachments } = makeApi({
      listAttachments: async () => page<AttachmentDto>([]),
    });
    renderPage(client);
    await waitFor(() => expect(listAttachments).toHaveBeenCalledWith({ limit: 40 }));

    await pickOption('按类型筛选', '图片');
    await waitFor(() => expect(listAttachments).toHaveBeenLastCalledWith({ kind: 1, limit: 40 }));

    await pickOption('按来源筛选', '视觉产物');
    await waitFor(() =>
      expect(listAttachments).toHaveBeenLastCalledWith({ kind: 1, origin: 2, limit: 40 }),
    );

    await pickOption('按范围筛选', '协作');
    await waitFor(() =>
      expect(listAttachments).toHaveBeenLastCalledWith({
        scope: 'shared',
        kind: 1,
        origin: 2,
        limit: 40,
      }),
    );

    await pickOption('按会话筛选', '未关联会话');
    await waitFor(() =>
      expect(listAttachments).toHaveBeenLastCalledWith({
        scope: 'shared',
        kind: 1,
        origin: 2,
        session_id: 'none',
        limit: 40,
      }),
    );

    fireEvent.change(screen.getByLabelText('搜索附件文件名'), { target: { value: ' photo ' } });
    await waitFor(
      () =>
        expect(listAttachments).toHaveBeenLastCalledWith({
          scope: 'shared',
          kind: 1,
          origin: 2,
          session_id: 'none',
          q: 'photo',
          limit: 40,
        }),
      { timeout: 2000 },
    );
  });

  it('scope 默认「全部」省略参数；切回全部后不再携带 scope', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client, listAttachments } = makeApi({
      listAttachments: async () => page<AttachmentDto>([]),
    });
    renderPage(client);
    await waitFor(() => expect(listAttachments).toHaveBeenCalledWith({ limit: 40 }));
    await pickOption('按范围筛选', '我的');
    await waitFor(() =>
      expect(listAttachments).toHaveBeenLastCalledWith({ scope: 'mine', limit: 40 }),
    );
    await pickOption('按范围筛选', '全部');
    await waitFor(() => expect(listAttachments).toHaveBeenLastCalledWith({ limit: 40 }));
  });
});

describe('AttachmentsPage 游标加载更多', () => {
  it('下一页带 before=nextCursor 追加去重，末页显示「已显示全部」', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    const { client, listAttachments } = makeApi({
      listAttachments: async (q) => {
        if (!q.before) {
          return page([att({ id: 'a-1', filename: '第一份.bin' })], '2026-12-31T10:00:00Z|a-1');
        }
        return page([att({ id: 'a-2', filename: '第二份.bin' })]);
      },
    });
    renderPage(client);
    expect(await screen.findByText('第一份.bin')).toBeInTheDocument();
    await clickWhenReady(() => screen.getByTestId('attachments-load-more'));
    expect(await screen.findByText('第二份.bin')).toBeInTheDocument();
    expect(listAttachments).toHaveBeenLastCalledWith({
      before: '2026-12-31T10:00:00Z|a-1',
      limit: 40,
    });
    expect(screen.getByTestId('attachments-count')).toHaveTextContent('已加载 2 项');
    expect(screen.getByTestId('attachments-all-loaded')).toBeInTheDocument();
    expect(screen.queryByTestId('attachments-load-more')).not.toBeInTheDocument();
  });
});

describe('AttachmentsPage 空态两态与错误重试', () => {
  it('无数据空态：还没有附件或产物 + 「去会话」CTA（/sessions）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client } = makeApi({ listAttachments: async () => page<AttachmentDto>([]) });
    renderPage(client);
    expect(await screen.findByText('还没有附件或产物')).toBeInTheDocument();
    const cta = screen.getByRole('link', { name: '去会话' });
    expect(cta).toHaveAttribute('href', '/sessions');
  });

  it('筛选无匹配空态：没有匹配的附件（无 CTA）', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    const { client } = makeApi({ listAttachments: async () => page<AttachmentDto>([]) });
    renderPage(client);
    expect(await screen.findByText('还没有附件或产物')).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('搜索附件文件名'), { target: { value: 'zzz' } });
    expect(await screen.findByText('没有匹配的附件', {}, { timeout: 2000 })).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: '去会话' })).not.toBeInTheDocument();
  });

  it('错误态：Alert + 重试按钮重拉成功', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    let call = 0;
    const { client } = makeApi({
      listAttachments: async () => {
        call += 1;
        if (call === 1) throw new Error('附件接口 500');
        return page([att({ id: 'a-ok', filename: '恢复后的文件.bin' })]);
      },
    });
    renderPage(client);
    expect(await screen.findByText('附件接口 500')).toBeInTheDocument();
    await clickWhenReady(() => screen.getByTestId('attachments-retry'));
    expect(await screen.findByText('恢复后的文件.bin')).toBeInTheDocument();
    expect(screen.queryByTestId('attachments-error')).not.toBeInTheDocument();
  });
});

describe('AttachmentsPage 删除确认', () => {
  it('二次确认明示会话卡降级 → DELETE /api/files/{id} → 本地移除', async () => {
    await setupMe(makeMeFixture({ teamPerms: ['menu:sessions'] }));
    vi.stubGlobal('fetch', vi.fn());
    const { client, deleteFile, listAttachments } = makeApi({
      listAttachments: async () =>
        page([att({ id: 'a-del-1', filename: '待删文件.bin', ownerUserId: 'u-1' })]),
    });
    renderPage(client);
    expect(await screen.findByText('待删文件.bin')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('attachment-delete'));
    expect(await screen.findByText(/删除附件「待删文件\.bin」？/)).toBeInTheDocument();
    expect(screen.getByText(/对应产物卡会降级为不可预览/)).toBeInTheDocument();
    await clickWhenReady(() => screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteFile).toHaveBeenCalledWith('a-del-1'));
    await waitFor(() => expect(screen.queryByText('待删文件.bin')).not.toBeInTheDocument());
    // 本地移除，不触发整页重拉
    expect(listAttachments).toHaveBeenCalledTimes(1);
    expect(screen.getByText('还没有附件或产物')).toBeInTheDocument();
  });
});
