// MessageBubble 渲染形态测试：空气泡守卫 / 思考不在本组件承载（独立思考行）/ 附件区 /
// 子代理通知行左侧卡分流（绝不冒充用户气泡）/ 长正文钳制容器（单一稳定 DOM 树）。
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { formatMessageTime, MessageBubble } from '@/components/MessageBubble';
import type { MessageAttachment, MessageItem } from '@/state/chat';

function msg(overrides: Partial<MessageItem>): MessageItem {
  return { kind: 'message', id: 'm1', role: 'assistant', text: '', ...overrides };
}

describe('MessageBubble 空气泡守卫', () => {
  it('text/thinking 全空且非流式不渲染任何容器', () => {
    const { container } = render(<MessageBubble item={msg({})} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('流式空正文（协议前缀待定期）：不渲染任何内容——无打字光标、不挂思考标签、不套气泡壳', () => {
    // 思考块期间无正文的消息行已不存在（思考是独立思考行）；流式空正文只剩
    // GOAL 协议前缀待定一种形态——隐藏帧不出内容
    const { container } = render(<MessageBubble item={msg({ streaming: true })} />);
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument();
    expect(container.querySelector('.rounded-2xl.border')).not.toBeInTheDocument();
    expect(container).toBeEmptyDOMElement();
  });

  it('流式正文无打字光标（参照 Xkn：animated:!1 / isAnimating:!1——推进感由逐词浮现承载）', () => {
    // 此前在块级 Markdown 根之后追加 inline-block 光标会独占一行：每条流式正文
    // 下方多出一行空白，流尾工作状态行被顶离正文
    const { container } = render(
      <MessageBubble item={msg({ text: '我先快速看', streaming: true })} />,
    );
    expect(screen.getByTestId('assistant-body')).toHaveTextContent('我先快速看');
    expect(container.querySelector('.typing')).toBeNull();
  });

  it('列宽规则 content-col 只挂一层：轮次外平铺正文行自挂，轮次内（flush）交给 TurnRow（规则在 index.css，jsdom 不跑布局只断言类名）', () => {
    const flat = render(<MessageBubble item={msg({ text: '正文答案' })} />);
    expect(screen.getByTestId('assistant-body').parentElement?.className).toContain('content-col');
    flat.unmount();
    render(<MessageBubble item={msg({ text: '正文答案' })} flush />);
    const col = screen.getByTestId('assistant-body').parentElement;
    expect(col?.className).not.toContain('content-col');
    expect(col?.className).toContain('w-full');
  });
});

describe('MessageBubble hover 复制钮（Z4 对齐参照实现）', () => {
  it('助手完成态气泡挂复制钮：点击写剪贴板正文并打勾反馈，1.2s 后复位', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    vi.useFakeTimers();
    render(<MessageBubble item={msg({ text: '正文答案' })} />);
    const btn = screen.getByTestId('msg-copy-btn');
    expect(btn).toBeInTheDocument();
    // hover 显形锚在正文下方的操作条上（参照 YU：mt-1 + 行 hover 显形——钮在
    // 流内不盖正文；jsdom 不跑 CSS，断言类名）
    const actions = screen.getByTestId('message-actions');
    expect(actions.className).toContain('opacity-0');
    expect(actions.className).toContain('group-hover/row:opacity-100');
    expect(btn.className).not.toContain('absolute');
    fireEvent.click(btn);
    // act flush 微任务：writeText resolve → setCopied(true) → re-render
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('正文答案');
    expect(btn).toHaveAttribute('data-copied', 'true');
    expect(btn.querySelector('[data-icon="check"]')).not.toBeNull();
    // 1.2s 后打勾复位
    act(() => {
      vi.advanceTimersByTime(1300);
    });
    expect(btn).not.toHaveAttribute('data-copied');
    vi.useRealTimers();
  });

  it('流式在途不挂复制钮（正文未定不提供半截复制）', () => {
    render(<MessageBubble item={msg({ text: '正在回', streaming: true })} />);
    expect(screen.queryByTestId('msg-copy-btn')).not.toBeInTheDocument();
  });

  it('用户气泡挂复制钮：复制用户原文', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<MessageBubble item={msg({ role: 'user', text: '帮我修这个 bug' })} />);
    fireEvent.click(screen.getByTestId('msg-copy-btn'));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('帮我修这个 bug');
  });
});

describe('MessageBubble 不承载思考呈现（思考是时间线的独立思考行——ReasoningRow）', () => {
  it('流式正文行不挂思考标签，正文照常', () => {
    // 流式期正文按字包 span 逐词浮现（参照 streamingReveal）——按正文容器的
    // 文本内容断言
    render(<MessageBubble item={msg({ text: '正文答案', streaming: true })} />);
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument();
    expect(screen.queryByText('思考')).not.toBeInTheDocument();
    expect(screen.getByTestId('assistant-body')).toHaveTextContent('正文答案');
  });

  it('完成态正文照常，无思考标签', () => {
    render(<MessageBubble item={msg({ text: '答案' })} />);
    expect(screen.queryByText('思考过程')).not.toBeInTheDocument();
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument();
    expect(screen.getByText('答案')).toBeInTheDocument();
  });
});

// ---- 用户气泡附件区（当轮实时） ----

const IMG: MessageAttachment = {
  id: 'u-1',
  name: '截图.png',
  mime: 'image/png',
  size: 2048,
  kind: 1,
  url: 'blob:mock-1',
};
const DOC: MessageAttachment = {
  id: 'u-2',
  name: '报告.pdf',
  mime: 'application/pdf',
  size: 1048576,
  kind: 2,
};
const DOC_URL: MessageAttachment = { ...DOC, id: 'u-3', url: 'blob:mock-doc' };

describe('MessageBubble 用户气泡附件区', () => {
  it('无附件项不渲染附件区（历史回放/纯文本消息形态不变）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '你好' })} />);
    expect(screen.queryByTestId('message-attachments')).not.toBeInTheDocument();
  });

  it('图片附件渲染 120px 缩略图（点击放大打开 lightbox，再点关闭）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '看图', attachments: [IMG] })} />);
    const thumb = screen.getByRole('button', { name: '放大查看 截图.png' });
    expect(thumb.querySelector('img')).toHaveAttribute('src', 'blob:mock-1');
    expect(thumb.querySelector('img')).toHaveClass('h-[120px]');
    // 默认无 lightbox，点击后 portal 到 body
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
    fireEvent.click(thumb);
    const lightbox = screen.getByTestId('attachment-lightbox');
    expect(lightbox.querySelector('img')).toHaveAttribute('alt', '截图.png');
    fireEvent.click(lightbox);
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
  });

  it('共享 ImageLightbox：ESC 同样关闭（item 282 A-2 抽共享组件后的回归锁）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '看图', attachments: [IMG] })} />);
    fireEvent.click(screen.getByRole('button', { name: '放大查看 截图.png' }));
    expect(screen.getByTestId('attachment-lightbox')).toBeInTheDocument();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
  });

  it('文档附件渲染文件胶囊（文件名+大小），不出缩略图', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC] })} />);
    expect(screen.getByTestId('attachment-capsule').textContent).toContain('报告.pdf');
    expect(screen.getByTestId('attachment-capsule').textContent).toContain('1.0 MB');
    expect(screen.queryByRole('button', { name: '放大查看 报告.pdf' })).not.toBeInTheDocument();
  });

  it('混合附件：图片缩略图与文档胶囊同区并存', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '材料', attachments: [IMG, DOC] })} />);
    expect(screen.getByRole('button', { name: '放大查看 截图.png' })).toBeInTheDocument();
    expect(screen.getByTestId('attachment-capsule')).toBeInTheDocument();
  });

  it('图片缩略图 hover 微放大（审计 P3 #23 对齐参考实现 scale(1.03)）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '看图', attachments: [IMG] })} />);
    const img = screen.getByRole('button', { name: '放大查看 截图.png' }).querySelector('img');
    expect(img?.className).toContain('hover:scale-[1.03]');
    expect(img?.className).toContain('transition-transform');
  });

  it('文档胶囊当轮有 url：包 <a download> 可取回原文件（审计 P3 #23）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC_URL] })} />);
    const capsule = screen.getByTestId('attachment-capsule');
    expect(capsule.tagName).toBe('A');
    expect(capsule).toHaveAttribute('href', 'blob:mock-doc');
    expect(capsule).toHaveAttribute('download', '报告.pdf');
  });

  it('文档胶囊无 url（回放路径）：维持纯展示 span 不可点（登记限制）', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '见附件', attachments: [DOC] })} />);
    const capsule = screen.getByTestId('attachment-capsule');
    expect(capsule.tagName).toBe('SPAN');
    expect(capsule.textContent).toContain('报告.pdf');
  });
});

// ---- 子代理通知行：不在消息流渲染（用户裁定：通知改面板方案——状态/时长/停止
// 由活动面板的子智能体目录承载；通知续跑轮的消息流形态 = 带来源标注的状态头
// + 回答。识别收口在派生层 chatFlow flowRows 整行滤除，此处仅锁渲染面） ----

const NOTICE_COMPLETED =
  '[sub-agent agent-market (01a250e0-0e98-772e-9beb-57de1b16e038) completed · run 8150e2e0-b938-444f-98d8-d2ae82472ada]\n报告全文第一行\nreport: ok';

describe('MessageBubble 子代理通知行（不渲染——通知改面板方案）', () => {
  it('user 消息匹配通知前缀：不渲染任何内容（无条目行、无气泡）', () => {
    const { container } = render(
      <MessageBubble item={msg({ role: 'user', text: NOTICE_COMPLETED })} />,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it('普通用户消息不误判：仍渲染右侧用户气泡', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '你好，帮我调研一下' })} />);
    expect(document.querySelector('.justify-end')).toBeInTheDocument();
    expect(document.querySelector('.md-user')).toBeInTheDocument();
  });

  it('assistant 消息携带同形前缀不识别（识别仅对 user 角色收口）', () => {
    render(<MessageBubble item={msg({ role: 'assistant', text: NOTICE_COMPLETED })} />);
    expect(screen.getByText(/sub-agent agent-market/)).toBeInTheDocument();
  });
});

// ---- 留言板摘要信封剥离（终验 D-2：digest 以用户口吻气泡展示的修正） ----
// 展示裁决（用户质疑「为啥会有这种展示」）：只剥不显——digest 是系统每轮 run 前
// 注入 user turn、给模型看的工具引导；实时气泡没有这一行，回放渲染成旁注会让
// 刷新前后多出一块内容（参照实现无此元素）。

describe('MessageBubble 留言板摘要信封（只剥不显）', () => {
  const DIGEST =
    'Message board: 1 channels, 0 unread notices. Use get_channels/list_threads to browse.';

  it('纯摘要行：不渲染任何内容（无系统旁注、无用户气泡）', () => {
    const { container } = render(<MessageBubble item={msg({ role: 'user', text: DIGEST })} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('尾部拼接形态：摘要剥离且不显示，用户原文照常右侧气泡', () => {
    render(<MessageBubble item={msg({ role: 'user', text: `帮我写调研报告${DIGEST}` })} />);
    expect(screen.queryByTestId('board-digest-note')).not.toBeInTheDocument();
    const body = document.querySelector('.md-user');
    expect(body?.textContent).toContain('帮我写调研报告');
    expect(body?.textContent).not.toContain('Message board:');
  });

  it('尾部拼接形态的复制钮：写剪贴板的是剥离后的用户原文', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<MessageBubble item={msg({ role: 'user', text: `帮我写调研报告${DIGEST}` })} />);
    fireEvent.click(screen.getByTestId('msg-copy-btn'));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('帮我写调研报告');
  });

  it('普通用户消息不含摘要句式：原样渲染，不误剥', () => {
    render(<MessageBubble item={msg({ role: 'user', text: '请发到 Message board 频道' })} />);
    expect(document.querySelector('.md-user')?.textContent).toContain('请发到 Message board 频道');
  });
});

// ---- 留言板来信行（用户裁定：留言板来信不该渲染在用户气泡里） ----
// 来信信封是别的会话发来、由 board 消费端注入本轮 user turn 的消息（落库在用户
// 文本同列）——剥出气泡，渲染成气泡下方的来信行（参照 ZCode
// chat.message.mailbox.from「来自 {sessionId} 的新消息」）。

describe('MessageBubble 留言板来信行（信封剥出用户气泡）', () => {
  const DIGEST =
    'Message board: 1 channels, 2 unread notices. Use get_channels/list_threads to browse.';
  const AUTHOR = '01a25dfa-ee08-71b5-a34c-55271f2ec483';
  const LETTER = `[board/general] ${AUTHOR} posted a new message: 接口文档已更新\n请 review 后合并\n谢谢`;
  const LETTER2 = `[board/ops] 01a25dfa-ee1c-717c-9e08-94c442a77147 posted a new message: 今晚 22:00 例行发布`;

  it('用户文本 + 摘要 + 来信：气泡只剩用户原文，逐封渲染来信行（频道名 + 「来自 {会话} 的新消息：首行」）', () => {
    const { container } = render(
      <MessageBubble
        item={msg({ role: 'user', text: `帮我看看频道\n${DIGEST}\n${LETTER}\n${LETTER2}` })}
      />,
    );
    const body = document.querySelector('.md-user');
    expect(body?.textContent).toContain('帮我看看频道');
    expect(body?.textContent).not.toContain('接口文档已更新');
    expect(body?.textContent).not.toContain('posted a new message');
    const rows = screen.getAllByTestId('board-entry-row');
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent('general');
    expect(rows[0]).toHaveTextContent(`来自 ${AUTHOR} 的新消息：接口文档已更新`);
    // 预览续行不进行（单行截断），全文在 title 里
    expect(rows[0]).not.toHaveTextContent('请 review 后合并');
    expect(rows[0]?.querySelector('button')?.getAttribute('title')).toBe(LETTER);
    expect(rows[1]).toHaveTextContent('ops');
    expect(rows[1]).toHaveTextContent('的新消息：今晚 22:00 例行发布');
    // 来信行排在气泡之后（输入内容下方的来源行——参照 PNn 来源徽标）
    const kids = [...(container.firstElementChild?.children ?? [])].map((k) =>
      k.querySelector('[data-testid="user-bubble"]')
        ? 'bubble'
        : k.querySelector('[data-testid="board-entry-row"]')
          ? 'letters'
          : 'other',
    );
    expect(kids.indexOf('letters')).toBeGreaterThan(kids.indexOf('bubble'));
  });

  it('来信行壳挂 content-col 收进 2/3 列，且只挂一层', () => {
    const { container } = render(
      <MessageBubble item={msg({ role: 'user', text: `帮我看看\n${LETTER}` })} />,
    );
    const row = screen.getByTestId('board-entry-row');
    expect(row.parentElement?.className).toBe('content-col');
    expect(container.querySelectorAll('.content-col')).toHaveLength(1);
    // 外层撑满行宽（脱离用户气泡的右对齐），内层收列
    expect(row.parentElement?.parentElement?.className).toContain('self-stretch');
  });

  it('复制钮写剪贴板的是用户原文（不含来信）', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<MessageBubble item={msg({ role: 'user', text: `帮我看看\n${DIGEST}\n${LETTER}` })} />);
    fireEvent.click(screen.getByTestId('msg-copy-btn'));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith('帮我看看');
  });

  it('点击来信行展开预览全文（多行原样），再点收起', () => {
    render(<MessageBubble item={msg({ role: 'user', text: `帮我看看\n${LETTER}` })} />);
    const btn = screen.getByRole('button', { name: '展开来信' });
    expect(btn).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByTestId('board-entry-body')).not.toBeInTheDocument();
    fireEvent.click(btn);
    expect(btn).toHaveAttribute('aria-expanded', 'true');
    // 换行原样保留（textContent 精确比对——多行正文不压成一行）
    expect(screen.getByTestId('board-entry-body').textContent).toBe(
      '接口文档已更新\n请 review 后合并\n谢谢',
    );
    // 展开后不再挂 title（全文已可见）
    expect(btn).not.toHaveAttribute('title');
    fireEvent.click(screen.getByRole('button', { name: '收起来信' }));
    expect(screen.queryByTestId('board-entry-body')).not.toBeInTheDocument();
  });

  it('只有来信的行（本轮无用户发言）：不出气泡，只有来信行', () => {
    const { container } = render(
      <MessageBubble item={msg({ role: 'user', text: `${DIGEST}\n${LETTER}` })} />,
    );
    expect(screen.queryByTestId('user-bubble')).not.toBeInTheDocument();
    expect(screen.getAllByTestId('board-entry-row')).toHaveLength(1);
    expect(container.textContent).not.toContain('Message board:');
  });

  it('实时气泡（用户输入原文）不受影响：句式出现在行中不误判', () => {
    render(
      <MessageBubble
        item={msg({ role: 'user', text: '日志里有 [board/x] someone posted a new message: hi' })}
      />,
    );
    expect(screen.queryByTestId('board-entry-row')).not.toBeInTheDocument();
    expect(document.querySelector('.md-user')?.textContent).toContain('日志里有');
  });
});

// ---- 长正文钳制容器（参照实现 GOt 单一稳定 DOM 树——闪屏振荡根因回归锁） ----

/** 可控 ResizeObserver 桩：记录观察目标与回调，测试侧手动派发「尺寸变化」。 */
interface RoStubInstance {
  targets: Element[];
  cb: ResizeObserverCallback;
  disconnected: boolean;
}
function installClampHarness(fullHeight: () => number) {
  const instances: RoStubInstance[] = [];
  class RoStub {
    targets: Element[] = [];
    disconnected = false;
    private inst: RoStubInstance;
    constructor(cb: ResizeObserverCallback) {
      this.inst = { targets: this.targets, cb, disconnected: false };
      instances.push(this.inst);
    }
    observe(el: Element) {
      this.targets.push(el);
    }
    unobserve() {}
    disconnect() {
      this.inst.disconnected = true;
    }
  }
  vi.stubGlobal('ResizeObserver', RoStub);
  // rAF 同步执行：RO 驱动的重测在派发通知的同一 act 内落定
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    cb(0);
    return 0;
  });
  vi.stubGlobal('cancelAnimationFrame', () => {});
  // 真机语义的 scrollHeight：overflow-hidden + maxHeight 裁剪下仍是内容自然高；
  // 一个节点若被当成「壳」（带 relative 类——旧实现把根节点复用成 120px 外壳的
  // 形态），它的 scrollHeight 就是外壳高 120
  vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
    if (this.classList.contains('relative')) return 120;
    return fullHeight();
  });
  return {
    instances,
    fire() {
      for (const inst of instances) {
        if (!inst.disconnected)
          inst.cb([], {
            observe() {},
            unobserve() {},
            disconnect() {},
          } as unknown as ResizeObserver);
      }
    },
    observed() {
      return instances.flatMap((i) => i.targets);
    },
  };
}

describe('MessageBubble 用户气泡长文本钳制容器（参照实现 GOt 同规格）', () => {
  /** 钳制壳（ClampedText 根）——用户气泡的首子。 */
  const clampRoot = () => screen.getByTestId('user-bubble').firstElementChild as HTMLElement;
  const clampNode = () => clampRoot().firstElementChild as HTMLElement;

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('长内容出展开钮（收起态 maxHeight 120px+渐隐遮罩）；点击展开=实测全高、钮移下方；再点收回', () => {
    installClampHarness(() => 500);
    render(<MessageBubble item={msg({ role: 'user', text: '长正文'.repeat(200) })} />);
    const root = clampRoot();
    const node = root.firstElementChild as HTMLElement;
    expect(node.style.maxHeight).toBe('120px');
    expect(node).toHaveClass('overflow-hidden');
    expect(node.className).toContain('mask-image:');
    const btn = screen.getByRole('button', { name: '展开' });
    expect(btn).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(btn);
    // 展开态=实测全高（参照 WOt：Math.max(实测, 120)px）——过渡得以双向动画
    expect(node.style.maxHeight).toBe('500px');
    expect(node.className).not.toContain('mask-image:');
    const collapse = screen.getByRole('button', { name: '收起' });
    expect(collapse).toHaveAttribute('aria-expanded', 'true');
    fireEvent.click(collapse);
    expect(node.style.maxHeight).toBe('120px');
    expect(screen.getByRole('button', { name: '展开' })).toBeInTheDocument();
  });

  it('单一稳定 DOM 树：钳制判定翻转与反复尺寸通知全程，RO 盯的是壳内同一个 ref 节点（闪屏振荡根因回归锁）', () => {
    let fullHeight = 50;
    const harness = installClampHarness(() => fullHeight);
    render(<MessageBubble item={msg({ role: 'user', text: '正文' })} />);
    const root = clampRoot();
    const node = root.firstElementChild as HTMLElement;
    const inner = node.firstElementChild as HTMLElement;
    // 壳恒在（relative 容器）+ ref 节点是壳的首子 + 内容层是其首子；矮内容不出钮
    expect(root).toHaveClass('relative', 'min-w-0', 'flex-1');
    expect(node).toHaveClass('overflow-hidden');
    expect(inner).toHaveClass('md-content');
    // 观察目标 = 壳的首子（ref 节点）+ 内容层——绝不可能是根/壳本身
    expect(harness.observed()).toEqual([node, inner]);
    expect(screen.queryByRole('button', { name: '展开' })).not.toBeInTheDocument();

    // 内容变高（容器变窄换行增多/字体加载）→ RO 报尺寸变化 → 判定翻为钳制
    fullHeight = 874;
    act(() => harness.fire());
    expect(screen.getByRole('button', { name: '展开' })).toBeInTheDocument();
    expect(node.style.maxHeight).toBe('120px');
    // 关键断言：翻转后树形不变——ref 节点仍是壳的首子、观察目标原样未增减、
    // 自身未被改写成壳（旧实现在此把根节点改成壳、ref 改指新节点，RO 从此
    // 盯着一个身份会变的节点）
    expect(root.firstElementChild).toBe(node);
    expect(node.firstElementChild).toBe(inner);
    expect(node.className).not.toContain('relative');
    expect(harness.observed()).toEqual([node, inner]);

    // 反复派发尺寸通知（真机振荡场景：判定翻转改布局 → RO 再报）：钳制态必须
    // 逐次收敛不动摇——旧实现在此 2↔0 逐次翻转（分屏面板 8s 内 3388 次突变）
    const seen: boolean[] = [];
    for (let i = 0; i < 8; i += 1) {
      act(() => harness.fire());
      seen.push(screen.queryByRole('button', { name: '展开' }) !== null);
    }
    expect(seen).toEqual([true, true, true, true, true, true, true, true]);
    expect(node.style.maxHeight).toBe('120px');
    expect(root.firstElementChild).toBe(node);
  });

  it('展开态实测值随尺寸变化跟踪（容器变窄/内容迟到长高）：RO 重测后 maxHeight 跟到新全高，展开态不裁内容', () => {
    let fullHeight = 500;
    const harness = installClampHarness(() => fullHeight);
    render(<MessageBubble item={msg({ role: 'user', text: '长正文'.repeat(200) })} />);
    const node = clampNode() as HTMLElement;
    fireEvent.click(screen.getByRole('button', { name: '展开' }));
    expect(node.style.maxHeight).toBe('500px');
    fullHeight = 900;
    act(() => harness.fire());
    expect(node.style.maxHeight).toBe('900px');
  });

  it('矮内容不出钮；流式在途不限高不出钮，收尾同帧落钳制+遮罩+钮', () => {
    installClampHarness(() => 500);
    const { rerender } = render(
      <MessageBubble item={msg({ role: 'user', text: '长正文'.repeat(200), streaming: true })} />,
    );
    const root = clampRoot();
    const node = root.firstElementChild as HTMLElement;
    expect(node.style.maxHeight).toBe('none');
    expect(screen.queryByRole('button', { name: '展开' })).not.toBeInTheDocument();
    // 流式收尾：钳制/遮罩/钮同一渲染落定，且 ref 节点不换
    rerender(<MessageBubble item={msg({ role: 'user', text: '长正文'.repeat(200) })} />);
    expect(root.firstElementChild).toBe(node);
    expect(node.style.maxHeight).toBe('120px');
    expect(node.className).toContain('mask-image:');
    expect(screen.getByRole('button', { name: '展开' })).toBeInTheDocument();
  });

  it('文本/行切换强制收回展开态（参照 GOt：行复用换内容不残留展开）', () => {
    installClampHarness(() => 500);
    const { rerender } = render(
      <MessageBubble item={msg({ role: 'user', text: '正文 A'.repeat(100) })} />,
    );
    const node = clampNode() as HTMLElement;
    fireEvent.click(screen.getByRole('button', { name: '展开' }));
    expect(node.style.maxHeight).toBe('500px');
    // 同行换文本
    rerender(<MessageBubble item={msg({ role: 'user', text: '正文 B'.repeat(100) })} />);
    expect(node.style.maxHeight).toBe('120px');
    expect(screen.getByRole('button', { name: '展开' })).toHaveAttribute('aria-expanded', 'false');
    // 同文本换行
    fireEvent.click(screen.getByRole('button', { name: '展开' }));
    rerender(<MessageBubble item={msg({ role: 'user', text: '正文 B'.repeat(100), id: 'm2' })} />);
    expect(node.style.maxHeight).toBe('120px');
  });

  it('助手正文不钳制（参照实现只钳用户气泡——助手正文裸排版恒全量）', () => {
    installClampHarness(() => 900);
    render(<MessageBubble item={msg({ text: '长正文'.repeat(200) })} />);
    const body = screen.getByTestId('assistant-body');
    expect(body).toHaveClass('md-content');
    expect(body.style.maxHeight).toBe('');
    expect(screen.queryByRole('button', { name: '展开' })).not.toBeInTheDocument();
  });
});

describe('formatMessageTime 消息时刻文案（参照 Ikn）', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('今天只显时刻；昨天「昨天 {time}」；同年月/日 + 时刻；跨年年/月/日 + 时刻', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 11, 10, 15, 30, 0));
    const at = (y: number, mo: number, d: number, h = 0, mi = 0) =>
      new Date(y, mo, d, h, mi).toISOString();
    expect(formatMessageTime(at(2026, 11, 10, 9, 5))).toBe('09:05');
    // 24 小时制（h23）：下午不带「下午」字样、正午 12 点不落成 12:xx 的 12 小时歧义
    expect(formatMessageTime(at(2026, 11, 10, 15, 30))).toBe('15:30');
    expect(formatMessageTime(at(2026, 11, 10, 0, 7))).toBe('00:07');
    expect(formatMessageTime(at(2026, 11, 9, 23, 59))).toBe('昨天 23:59');
    expect(formatMessageTime(at(2026, 0, 2, 8, 0))).toBe('1/2 08:00');
    expect(formatMessageTime(at(2025, 11, 31, 8, 0))).toBe('2025/12/31 08:00');
  });

  it('无效时刻返回空串（操作条不出时间）：缺省 / 不可解析 / 纪元零', () => {
    expect(formatMessageTime(undefined)).toBe('');
    expect(formatMessageTime('')).toBe('');
    expect(formatMessageTime('不是时间')).toBe('');
    expect(formatMessageTime('1970-01-01T00:00:00.000Z')).toBe('');
  });

  it('完成态气泡操作条挂时刻（随操作条显形）；流式在途不挂', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 11, 10, 15, 30, 0));
    const timestamp = new Date(2026, 11, 10, 15, 20, 0).toISOString();
    const { unmount } = render(<MessageBubble item={msg({ text: '答', timestamp })} />);
    expect(screen.getByTestId('msg-time')).toHaveTextContent('15:20');
    expect(
      screen.getByTestId('msg-time').closest('[data-testid="message-actions"]'),
    ).not.toBeNull();
    unmount();
    render(<MessageBubble item={msg({ text: '在途', timestamp, streaming: true })} />);
    expect(screen.queryByTestId('msg-time')).not.toBeInTheDocument();
  });
});

// ---- 期B B2 回放轻引用：fileId 附件经 /api/files/{id} Bearer fetch 重建图片气泡 ----

describe('MessageBubble 回放附件（fileId 惰性加载）', () => {
  it('fileId+image 附件：fetch blob 后渲染缩略图（replay-attachment-image）', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) }),
    );
    render(
      <MessageBubble
        item={{
          kind: 'message',
          id: 'm-replay-1',
          role: 'user',
          text: '看这张图',
          attachments: [
            { id: 'file-9', name: '图片 1', mime: 'image/png', size: 9, kind: 1, fileId: 'file-9' },
          ],
        }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId('replay-attachment-image')).toBeInTheDocument();
    });
    const img = screen.getByTestId('replay-attachment-image') as HTMLImageElement;
    expect(img.src).toContain('blob:');
  });

  it('fetch 失败：回落占位胶囊（预览不可用），不渲染缩略图', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, blob: () => Promise.reject() }));
    render(
      <MessageBubble
        item={{
          kind: 'message',
          id: 'm-replay-2',
          role: 'user',
          text: '看这张图',
          attachments: [
            { id: 'file-8', name: '图片 1', mime: 'image/png', size: 9, kind: 1, fileId: 'file-8' },
          ],
        }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByText('🖼 图片 1（预览不可用）')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('replay-attachment-image')).not.toBeInTheDocument();
  });

  it('回放图片附件：缩略图点击打开 lightbox（与实时态同款——G2 图片类回放对齐回归锁）', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) }),
    );
    render(
      <MessageBubble
        item={{
          kind: 'message',
          id: 'm-replay-3',
          role: 'user',
          text: '看这张图',
          attachments: [
            { id: 'file-7', name: '图片 1', mime: 'image/png', size: 9, kind: 1, fileId: 'file-7' },
          ],
        }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId('replay-attachment-image')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '放大查看 图片 1' }));
    const lightbox = screen.getByTestId('attachment-lightbox');
    expect(lightbox.querySelector('img')).toHaveAttribute('alt', '图片 1');
    // 点击遮罩关闭（与实时态同交互）
    fireEvent.click(lightbox);
    expect(screen.queryByTestId('attachment-lightbox')).not.toBeInTheDocument();
  });
});

// ---- item 272 G2：回放非图附件下载胶囊（字节直出——fetch → Blob → a[download]） ----

describe('MessageBubble 回放非图附件下载胶囊（item 272 G2）', () => {
  const PDF_ATT: MessageAttachment = {
    id: 'f-pdf',
    name: '文件 1',
    mime: 'application/pdf',
    size: 3,
    kind: 3,
    fileId: 'f-pdf',
  };

  /** 捕获 a[download]：组件点击后立即 remove 节点——在 click 原型桩里截住 this
   *（jsdom 的 click 定义在 HTMLElement.prototype；fireEvent 走 dispatchEvent
   * 不经此方法，只有组件显式的 a.click() 会被截到）。 */
  function captureAnchorClicks(): HTMLAnchorElement[] {
    const anchors: HTMLAnchorElement[] = [];
    vi.spyOn(HTMLElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
      anchors.push(this);
    });
    return anchors;
  }

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('fileId 非图附件：渲染下载胶囊（button），点击经 /api/files/{id} Bearer 拉字节直出，下载名取 Content-Disposition filename*', async () => {
    const anchors = captureAnchorClicks();
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      headers: new Headers({
        'content-disposition': `attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf`,
      }),
      blob: () => Promise.resolve(new Blob(['pdf'], { type: 'application/pdf' })),
    });
    vi.stubGlobal('fetch', fetchMock);
    render(
      <MessageBubble
        item={{ kind: 'message', id: 'm-dl-1', role: 'user', text: '资料', attachments: [PDF_ATT] }}
      />,
    );
    const capsule = screen.getByTestId('replay-attachment-download');
    expect(capsule.tagName).toBe('BUTTON');
    expect(capsule).toHaveAttribute('aria-label', '下载 文件 1');
    expect(capsule.textContent).toContain('3 B');
    // 不预取：挂载零请求（字节只在用户点击时取）
    expect(fetchMock).not.toHaveBeenCalled();
    fireEvent.click(capsule);
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(fetchMock).toHaveBeenCalledWith('/api/files/f-pdf', { headers: undefined });
    expect(anchors[0]?.download).toBe('报告.pdf');
    expect(anchors[0]?.href).toMatch(/^blob:/);
  });

  it('Content-Disposition 缺席：下载名回退链兜底 file-{id}', async () => {
    const anchors = captureAnchorClicks();
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        headers: new Headers(),
        blob: () => Promise.resolve(new Blob(['zip'], { type: 'application/zip' })),
      }),
    );
    render(
      <MessageBubble
        item={{
          kind: 'message',
          id: 'm-dl-2',
          role: 'user',
          text: '资料',
          attachments: [{ ...PDF_ATT, id: 'f-zip', fileId: 'f-zip', mime: 'application/zip' }],
        }}
      />,
    );
    fireEvent.click(screen.getByTestId('replay-attachment-download'));
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(anchors[0]?.download).toBe('file-f-zip');
  });

  it('fetch 失败：胶囊落失败态（可点击重试），恢复后仍可直出', async () => {
    const anchors = captureAnchorClicks();
    const fetchMock = vi.fn().mockResolvedValueOnce({ ok: false, headers: new Headers() });
    vi.stubGlobal('fetch', fetchMock);
    render(
      <MessageBubble
        item={{ kind: 'message', id: 'm-dl-3', role: 'user', text: '资料', attachments: [PDF_ATT] }}
      />,
    );
    fireEvent.click(screen.getByTestId('replay-attachment-download'));
    const failed = await screen.findByTestId('replay-attachment-download');
    expect(failed).toHaveAttribute('data-failed', 'true');
    expect(failed.textContent).toContain('下载失败');
    expect(anchors).toHaveLength(0);
    // 重试成功
    fetchMock.mockResolvedValueOnce({
      ok: true,
      headers: new Headers({ 'content-disposition': 'attachment; filename=report.pdf' }),
      blob: () => Promise.resolve(new Blob(['pdf'], { type: 'application/pdf' })),
    });
    fireEvent.click(failed);
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(anchors[0]?.download).toBe('report.pdf');
    expect(screen.getByTestId('replay-attachment-download')).not.toHaveAttribute('data-failed');
  });

  // item 316 G7 F-5（G2 前端收口回归锁）：纯文件消息（正文为空 + 仅非图锚）——
  // G2 注锚泛化后这类消息不再整行消失，以「文件 1」下载胶囊呈现；胶囊经抽取后的
  // downloadAttachmentFile 仍直出字节（Content-Disposition 命名）。
  it('F-5 纯文件消息（无正文）：渲染「文件 1」下载胶囊且点击可下载', async () => {
    const anchors = captureAnchorClicks();
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        headers: new Headers({
          'content-disposition': `attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf`,
        }),
        blob: () => Promise.resolve(new Blob(['pdf'], { type: 'application/pdf' })),
      }),
    );
    render(
      <MessageBubble
        item={{ kind: 'message', id: 'm-f5', role: 'user', text: '', attachments: [PDF_ATT] }}
      />,
    );
    const capsule = screen.getByTestId('replay-attachment-download');
    expect(capsule).toHaveTextContent('文件 1');
    fireEvent.click(capsule);
    await waitFor(() => expect(anchors).toHaveLength(1));
    expect(anchors[0]?.download).toBe('报告.pdf');
  });
});
