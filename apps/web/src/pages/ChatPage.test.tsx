import { cleanup, createEvent, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { SseEvent } from '@/api/types';

// jsdom 无布局引擎：滚动容器 clientWidth/clientHeight 恒 0，TanStack Virtual 挂载后
// 首次量测（getRect）会把视口裁成 0 高（initialRect 被覆盖）→ 无可见虚拟行、消息不渲染。
// stub 出非零视口让虚拟行得以渲染（与 TanStack Virtual 官方测试同款手法；仅本文件生效）
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
  // jsdom 未实现滚动语义（Element.scrollTo 会打 Not implemented 错误）：
  // 轮次跳转定位侧 noop 化——断言走 flash class 与 msg-{origIdx} 锚
  HTMLElement.prototype.scrollTo = () => {};
});

type SseHandler = (event: SseEvent) => void;

/** 路由化 mock：直接在 ApiClient 层短路（GET 会话/事件返回历史，run 流捕获回调句柄）。
 * opts.session/models：会话 DTO 与模型列表自定义（vision 门控链路用）。 */
function makeClient(
  events: string,
  opts?: { session?: Record<string, unknown>; models?: unknown },
) {
  const sseHandlers: SseHandler[] = [];
  const calls: Array<{ path: string; json: unknown }> = [];
  // 会话附件抽屉（F-4）数据面：默认空页（Drawer 测试按调用次数断言重拉）
  const listSessionAttachments = vi.fn(async () => ({ items: [], nextCursor: null }));
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      if (path.endsWith('/api/sessions/s-1')) {
        return opts?.session ?? { id: 's-1', title: '测试会话', teamId: 't-1' };
      }
      if (path.includes('/events')) {
        return JSON.parse(events).data;
      }
      if (path.includes('/api/teams/') && path.endsWith('/models')) {
        const m = opts?.models;
        if (m instanceof Error) throw m;
        return m ?? [];
      }
      return null;
    }),
    // 团队供应商清单（快切富菜单 desc 数据源——控件 zcode 化批）：默认空
    listProviders: vi.fn(async () => []),
    listSessionAttachments,
    sseFetch: vi.fn((_path: string, opts: { json: unknown; onEvent: SseHandler }) => {
      calls.push({ path: '/api/sessions/s-1/run', json: opts.json });
      sseHandlers.push(opts.onEvent);
      return Promise.resolve();
    }),
    // 附件上传通道（拖拽文件入会话 Z2 / 「+」链路共用）：固定回执
    upload: vi.fn(async (_teamId: string, file: File) => ({
      id: `u-${file.name}`,
      kind: 1,
      mime: file.type,
      size: BigInt(file.size),
      digest: 'd',
    })),
  } as unknown as ApiClient;
  return {
    client,
    calls,
    emit: (e: SseEvent) => sseHandlers.forEach((h) => h(e)),
    listSessionAttachments,
  };
}

const EMPTY_EVENTS = JSON.stringify({
  code: 0,
  message: 'ok',
  data: {
    items: [
      {
        ordinal: 1,
        kind: 'message',
        role: 1,
        text: '帮我修这个 bug',
        createdAt: '2026-11-22T08:00:00Z',
      },
      {
        ordinal: 2,
        kind: 'message',
        role: 2,
        text: '好的，正在修复。',
        createdAt: '2026-11-22T08:00:05Z',
      },
    ],
    nextCursor: null,
  },
});

function renderChat(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1']}>
        <Routes>
          <Route path="/sessions/:id" element={<ChatPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('ChatPage', () => {
  it('顶栏无「会话设置」入口（设置页退役批——owner 裁定顶栏只留返回列表+标题）', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    expect(screen.queryByRole('link', { name: '会话设置' })).not.toBeInTheDocument();
  });

  it('渲染历史回放消息', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    expect(screen.getByText('好的，正在修复。')).toBeInTheDocument();
  });

  it('流式 text_delta 增量渲染到 assistant 气泡', async () => {
    const { client, emit } = makeClient(
      JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }),
    );
    renderChat(client);
    const box = await screen.findByRole('textbox', { name: '消息输入框' });
    // 现状对齐：emit 经 useRunStream.start 注册的 onEvent 通道进入 reducer，
    // 无在途 run 时通道为空——先发送一条消息建立流通道再注入增量
    await userEvent.type(box, '开始');
    await userEvent.click(screen.getByRole('button', { name: '发送' }));
    emit({ type: 'text_delta', delta: '流式' } as SseEvent);
    emit({ type: 'text_delta', delta: '输出' } as SseEvent);
    // 流式期正文按字包 span 逐词浮现（参照 streamingReveal）——按正文容器的
    // 文本内容断言，不按单节点全文匹配
    await waitFor(() => expect(screen.getByTestId('assistant-body')).toHaveTextContent('流式输出'));
  });

  it('发送输入触发 run 流并乐观显示用户消息', async () => {
    const { client, calls } = makeClient(
      JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }),
    );
    renderChat(client);
    const box = await screen.findByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '第一句');
    await userEvent.click(screen.getByRole('button', { name: '发送' }));
    expect(screen.getByText('第一句')).toBeInTheDocument();
    await waitFor(() =>
      expect(
        // useRunRestore 挂载期先查 GET run（无请求体 json=undefined，同路径落
        // calls）——POST 体取该路径下带 json 的最后一条记录，绕开恢复链查询噪音
        [...calls].reverse().find((c) => c.path === '/api/sessions/s-1/run' && c.json !== undefined)
          ?.json,
      ).toEqual({
        messages: [{ role: 'user', text: '第一句' }],
      }),
    );
  });

  it('steer_accepted 弹出内联提示（3 秒自动消退）', async () => {
    // shouldAdvanceTime：fake 时间自动随真实 tick 推进——userEvent 内部定时器不被饿死，
    // 也不向后续用例泄漏饿死态（普通 useFakeTimers 会卡死异步链）
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { client, emit } = makeClient(
        JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }),
      );
      renderChat(client);
      const box = await screen.findByRole('textbox', { name: '消息输入框' });
      await userEvent.type(box, '开始');
      await userEvent.click(screen.getByRole('button', { name: '发送' }));
      emit({ type: 'steer_accepted', note: 'steer s1 已注入' });
      expect(await screen.findByTestId('steer-notice')).toBeInTheDocument();
      expect(screen.getByText(/已加入当前轮/)).toBeInTheDocument();
      // 3 秒计时到期自动消账（组件侧 dispatch steer_note_dismiss；act 外更新经 waitFor 收敛）
      await vi.advanceTimersByTimeAsync(3100);
      await waitFor(() => expect(screen.queryByTestId('steer-notice')).not.toBeInTheDocument());
    } finally {
      vi.useRealTimers();
    }
  });

  it('运行中主按钮变“打断”并 POST cancel，运行中提交默认去向=注入当前轮（POST /steer 不入队）', async () => {
    const { client, calls, emit } = makeClient(
      JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }),
    );
    renderChat(client);
    const box = await screen.findByRole('textbox', { name: '消息输入框' });
    // 同上：先建立在途 run，run_started 才能经 SSE 通道把 running 置真
    await userEvent.type(box, '开始');
    await userEvent.click(screen.getByRole('button', { name: '发送' }));
    emit({ type: 'run_started', runId: 'r-1' });
    await waitFor(() => expect(screen.getByRole('button', { name: '打断' })).toBeInTheDocument());
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '换个思路');
    // 默认去向=注入当前轮（item 331 owner 追加拍板）：提交直达 POST /steer 不入队
    await userEvent.click(screen.getByRole('button', { name: '注入当前轮' }));
    await waitFor(() =>
      expect(calls.find((c) => c.path === '/api/sessions/s-1/steer')).toBeDefined(),
    );
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '打断' }));
    await waitFor(() =>
      expect(calls.find((c) => c.path === '/api/sessions/s-1/cancel')).toBeDefined(),
    );
  });

  it('轮次导航：用户轮轨道渲染 + 点击跳转定位 turn-flash 高亮', async () => {
    // 两轮完整问答：items 下标 0/2 为用户轮（msg-{origIdx} 锚语义）
    const { client } = makeClient(
      JSON.stringify({
        code: 0,
        message: 'ok',
        data: {
          items: [
            {
              ordinal: 1,
              kind: 'message',
              role: 1,
              text: '第一轮提问',
              createdAt: '2026-11-22T08:00:00Z',
            },
            {
              ordinal: 2,
              kind: 'message',
              role: 2,
              text: '第一轮回答',
              createdAt: '2026-11-22T08:00:05Z',
            },
            {
              ordinal: 3,
              kind: 'message',
              role: 1,
              text: '第二轮提问',
              createdAt: '2026-11-22T08:01:00Z',
            },
            {
              ordinal: 4,
              kind: 'message',
              role: 2,
              text: '第二轮回答',
              createdAt: '2026-11-22T08:01:05Z',
            },
          ],
          nextCursor: null,
        },
      }),
    );
    renderChat(client);
    await waitFor(() => expect(screen.getByText('第二轮提问')).toBeInTheDocument());
    // 轨道渲染：2 用户轮 → 2 短横线（title 序号 + 时间段 + 预览——审计 P3 #22
    // 回放行 createdAt 进 title；本地时区动态期望防跨时区翻车）
    const dashes = document.querySelectorAll('.rail-dash');
    expect(dashes.length).toBe(2);
    const d2 = new Date('2026-11-22T08:01:00Z');
    const pad2 = (x: number) => String(x).padStart(2, '0');
    expect(dashes[1]?.getAttribute('title')).toBe(
      `#2 · ${pad2(d2.getHours())}:${pad2(d2.getMinutes())} · 第二轮提问`,
    );
    // msg-{origIdx} DOM 锚（items 下标语义映射到虚拟行）
    expect(document.getElementById('msg-0')).not.toBeNull();
    expect(document.getElementById('msg-2')).not.toBeNull();
    // 点击第二轮短横线 → 虚拟行 scrollToIndex 定位 + turn-flash 短暂高亮
    const second = dashes[1];
    if (!second) throw new Error('轮次短横线未渲染');
    await userEvent.click(second);
    await waitFor(() =>
      expect(document.getElementById('msg-2')?.className).toContain('turn-flash'),
    );
    // 极简刻度条无上下箭头（对齐参照实现 jAn/MAn）；刻度悬停出该轮预览卡
    //（问题 + 回答预览——回答取该轮助手正文）
    expect(screen.queryByTitle('跳转至会话开头')).toBeNull();
    fireEvent.pointerEnter(second);
    const card = screen.getByTestId('turn-card');
    expect(card.querySelector('.rail-card-q')?.textContent).toBe('第二轮提问');
    expect(card.querySelector('.rail-card-a')?.textContent).toBe('第二轮回答');
  });

  it('无用户轮次时不渲染轮次轨道', async () => {
    // 仅 assistant 消息（无用户提问轮）：轨道整体退场
    const { client } = makeClient(
      JSON.stringify({
        code: 0,
        message: 'ok',
        data: {
          items: [
            {
              ordinal: 1,
              kind: 'message',
              role: 2,
              text: '只有回答',
              createdAt: '2026-11-22T08:00:05Z',
            },
          ],
          nextCursor: null,
        },
      }),
    );
    renderChat(client);
    await waitFor(() => expect(screen.getByText('只有回答')).toBeInTheDocument());
    expect(screen.queryByTestId('turn-nav')).toBeNull();
  });

  it('留言板来信：渲染成来信行不进用户气泡；只有来信的行不落导航刻度，带来信的用户轮预览不含来信', async () => {
    const DIGEST =
      'Message board: 1 channels, 2 unread notices. Use get_channels/list_threads to browse.';
    const LETTER =
      '[board/general] 01a25dfa-ee08-71b5-a34c-55271f2ec483 posted a new message: 接口文档已更新\n请 review 后合并';
    const { client } = makeClient(
      JSON.stringify({
        code: 0,
        message: 'ok',
        data: {
          items: [
            {
              ordinal: 1,
              kind: 'message',
              role: 1,
              text: '帮我看看频道',
              createdAt: '2026-11-22T08:00:00Z',
            },
            {
              ordinal: 2,
              kind: 'message',
              role: 2,
              text: '好的。',
              createdAt: '2026-11-22T08:00:05Z',
            },
            // 用户文本 + 摘要 + 来信（落库形态）
            {
              ordinal: 3,
              kind: 'message',
              role: 1,
              text: `再确认一下\n${DIGEST}\n${LETTER}`,
              createdAt: '2026-11-22T08:01:00Z',
            },
            {
              ordinal: 4,
              kind: 'message',
              role: 2,
              text: '已确认。',
              createdAt: '2026-11-22T08:01:05Z',
            },
            // 只有来信（本轮无用户发言）
            {
              ordinal: 5,
              kind: 'message',
              role: 1,
              text: `${DIGEST}\n[board/ops] 01a25dfa-ee1c-717c-9e08-94c442a77147 posted a new message: 今晚 22:00 发布`,
              createdAt: '2026-11-22T08:02:00Z',
            },
            {
              ordinal: 6,
              kind: 'message',
              role: 2,
              text: '收到。',
              createdAt: '2026-11-22T08:02:05Z',
            },
          ],
          nextCursor: null,
        },
      }),
    );
    renderChat(client);
    await waitFor(() => expect(screen.getAllByTestId('board-entry-row')).toHaveLength(2));
    // 来信不进用户气泡；只有来信的行不出气泡
    expect([...document.querySelectorAll('.md-user')].map((b) => b.textContent)).toEqual([
      '帮我看看频道',
      '再确认一下',
    ]);
    // 导航：两个用户轮（只有来信的行不落刻度），第二轮预览不含来信
    const dashes = document.querySelectorAll('.rail-dash');
    expect(dashes.length).toBe(2);
    expect(dashes[1]?.getAttribute('title')).toContain('· 再确认一下');
    expect(dashes[1]?.getAttribute('title')).not.toContain('接口文档已更新');
  });

  it('vision 门控（审计 P3 #24）：无 VL 会话模型显示提示行，VL/默认模型不显示', async () => {
    // 会话绑定无 vision 模型 → capabilities.vision=false → 提示行 + 门控
    const noVision = makeClient(EMPTY_EVENTS, {
      session: { id: 's-1', title: '测试会话', teamId: 't-1', modelId: 'm-text-only' },
      models: [
        {
          id: 'm-text-only',
          providerId: 'p-1',
          modelKey: 'text-only',
          displayName: '纯文本模型',
          capabilities: { contextWindow: 200000, thinking: true, vision: false, maxOutput: 8192 },
          isDefault: false,
        },
      ],
    });
    renderChat(noVision.client);
    expect(await screen.findByTestId('vision-hint')).toHaveTextContent('当前模型不支持图片输入');
    // 对照：默认模型有 vision（modelId 缺失 → isDefault 命中）→ 无提示行
    cleanup();
    const withVision = makeClient(EMPTY_EVENTS, {
      models: [
        {
          id: 'm-vl',
          providerId: 'p-1',
          modelKey: 'vl',
          displayName: '视觉模型',
          capabilities: { contextWindow: 200000, thinking: true, vision: true, maxOutput: 8192 },
          isDefault: true,
        },
      ],
    });
    renderChat(withVision.client);
    await waitFor(() => expect(screen.queryByTestId('vision-hint')).not.toBeInTheDocument());
  });

  it('models 拉取失败不门控（能力未知收走功能是误伤——静默回落缺省放行）', async () => {
    const { client } = makeClient(EMPTY_EVENTS, {
      session: { id: 's-1', title: '测试会话', teamId: 't-1', modelId: 'm-x' },
      models: new Error('boom'),
    });
    renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    // httpFetch reject → catch 静默 → visionEnabled 缺省 true，无提示行
    expect(screen.queryByTestId('vision-hint')).not.toBeInTheDocument();
  });
});

describe('ChatPage 拖拽文件入会话（Z2 对齐参照实现）', () => {
  /** jsdom DragEvent 无构造器：fireEvent 以普通事件派发并挂 dataTransfer。 */
  function dragPayload(types: string[], files: File[] = []) {
    return {
      dataTransfer: {
        types,
        files: {
          length: files.length,
          [Symbol.iterator]: Array.prototype[Symbol.iterator],
          ...Object.fromEntries(files.map((f, i) => [i, f])),
        },
      },
    };
  }

  it('Files 拖拽悬停渲染全窗遮罩药丸（松开以添加附件）', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    fireEvent.dragOver(root, dragPayload(['Files']));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    expect(screen.getByText('松开以添加附件')).toBeInTheDocument();
  });

  it('非 Files 拖拽（纯文本）不显遮罩', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    fireEvent.dragOver(root, dragPayload(['text/plain']));
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
  });

  it('drop 落文件走 upload 链路 + 遮罩收场 + chip 呈现', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    const file = new File(['x'], '拖拽.png', { type: 'image/png' });
    fireEvent.dragOver(root, dragPayload(['Files']));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    fireEvent.drop(root, dragPayload(['Files'], [file]));
    // 遮罩收场
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
    // upload 通道被调用（client.upload——Composer pickFiles 同链路）
    await waitFor(() => expect(client.upload).toHaveBeenCalledWith('t-1', file));
    // chip 呈现（图片 chip alt=文件名）
    expect(screen.getByAltText('拖拽.png')).toBeInTheDocument();
  });

  it('drop 无文件（悬停后被清除）不注入、遮罩收场', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    fireEvent.dragOver(root, dragPayload(['Files']));
    fireEvent.drop(root, dragPayload(['Files'], []));
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
    expect(client.upload).not.toHaveBeenCalled();
  });

  it('拖离容器 / 离开窗口立即收遮罩（不等 300ms 兜底）；子元素间穿越不收', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    // jsdom 无 DragEvent 构造器：回落普通 Event 会丢弃 init 里的 relatedTarget——
    // 建事件后手动定义
    const dragLeaveTo = (target: EventTarget | null) => {
      const evt = createEvent.dragLeave(root, dragPayload(['Files']));
      Object.defineProperty(evt, 'relatedTarget', { value: target, configurable: true });
      fireEvent(root, evt);
    };
    fireEvent.dragOver(root, dragPayload(['Files']));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    // 子元素间穿越：进入的元素仍在容器内
    dragLeaveTo(root.querySelector('textarea'));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    // 拖离容器：relatedTarget 在容器外
    dragLeaveTo(document.body);
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
    // 离开窗口：relatedTarget=null
    fireEvent.dragOver(root, dragPayload(['Files']));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    dragLeaveTo(null);
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
  });

  it('types 不带 Files 但 items 含 file 项：同样按文件拖拽显遮罩；dragover 标 copy', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    const payload = dragPayload([], []);
    (payload.dataTransfer as Record<string, unknown>).items = [{ kind: 'file' }];
    fireEvent.dragOver(root, payload);
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    // dragover 已标 dropEffect=copy（不触发浏览器默认的打开文件）
    expect((payload.dataTransfer as Record<string, unknown>).dropEffect).toBe('copy');
  });

  it('拖拽中窗口失焦收遮罩', async () => {
    const { client } = makeClient(EMPTY_EVENTS);
    const { container } = renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const root = container.querySelector('.chat-page-root') as HTMLElement;
    fireEvent.dragOver(root, dragPayload(['Files']));
    expect(screen.getByTestId('drag-overlay')).toBeInTheDocument();
    fireEvent.blur(window);
    expect(screen.queryByTestId('drag-overlay')).not.toBeInTheDocument();
  });
});

// item 316 G7 F-4：会话附件抽屉（header-right 按钮 + Drawer 420 + artifact_created/
// run_finished 刷新）——入口/首拉/空态/刷新信号锁。
describe('ChatPage 会话附件抽屉（F-4）', () => {
  it('顶栏「附件」按钮打开 Drawer → 首拉 GET /api/sessions/{id}/attachments + 空态', async () => {
    const { client, listSessionAttachments } = makeClient(EMPTY_EVENTS);
    renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    const btn = screen.getByTestId('chat-attachments-btn');
    expect(btn).toHaveTextContent('附件');
    await userEvent.click(btn);
    expect(await screen.findByTestId('chat-attachments-drawer')).toBeInTheDocument();
    expect(screen.getByText('会话附件')).toBeInTheDocument();
    await waitFor(() => expect(listSessionAttachments).toHaveBeenCalledWith('s-1', { limit: 40 }));
    expect(await screen.findByTestId('chat-attachments-empty')).toHaveTextContent(
      '本会话还没有附件或产物',
    );
  });

  it('抽屉开启期间 artifact_created / run_finished 到达 → 重拉第一页', async () => {
    const { client, emit, listSessionAttachments } = makeClient(EMPTY_EVENTS);
    renderChat(client);
    const box = await screen.findByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '开始');
    await userEvent.click(screen.getByRole('button', { name: '发送' }));
    // 先建立 run SSE 通道（onEvent 注册），随后打开抽屉（首拉 1 次）
    await userEvent.click(screen.getByTestId('chat-attachments-btn'));
    await waitFor(() => expect(listSessionAttachments).toHaveBeenCalledTimes(1));
    emit({
      type: 'artifact_created',
      objectKey: 'k/1.png',
      digest: 'd',
      filename: 'f.png',
      mime: 'image/png',
      size: 1,
      fileId: 'fid-1',
    } as unknown as SseEvent);
    await waitFor(() => expect(listSessionAttachments).toHaveBeenCalledTimes(2));
    emit({ type: 'run_finished', runId: 'r-1' } as SseEvent);
    await waitFor(() => expect(listSessionAttachments).toHaveBeenCalledTimes(3));
  });
});
