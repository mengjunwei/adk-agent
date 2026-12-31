// Markdown 渲染组件测试（对齐参照实现 tW）：代码块工具面（只有换行 + 复制）、
// 表格工具条、行内码 / 链接分流、流式 / 静态模式分流。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Markdown } from '@/components/markdown';

const CODE = '```ts\nconst a = 1;\nconst b = 2;\n```';
const TABLE = '| 名称 | 数量 |\n| --- | --- |\n| 甲 | 1 |\n| 乙 | 2 |\n';

function mockClipboard() {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.assign(navigator, { clipboard: { writeText } });
  return writeText;
}

describe('Markdown 代码块（参照 yXt + rC + oC）', () => {
  it('头行只有「自动换行 / 复制代码」两钮：无下载钮、无行号、无限高滚动', async () => {
    const { container } = render(<Markdown>{CODE}</Markdown>);
    const block = screen.getByTestId('md-code-block');
    expect(block.getAttribute('data-language')).toBe('ts');
    const labels = [...block.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'));
    expect(labels).toEqual(['自动换行', '复制代码']);
    expect(container.querySelector('[data-streamdown="code-block-download-button"]')).toBeNull();
    // 行号关（lineNumbers=false）：code 元素不带计数器类；限高关：body 无 max-height
    const body = block.querySelector('[data-streamdown="code-block-body"]');
    expect(body).not.toBeNull();
    expect(body?.querySelector('code')?.className ?? '').not.toContain('counter-increment');
    expect(body?.getAttribute('style') ?? '').not.toContain('max-height');
    await waitFor(() => expect(block.textContent).toContain('const b = 2;'));
  });

  it('复制代码：写剪贴板的是代码源码，随后出「已复制」播报，2 秒后复位', async () => {
    const writeText = mockClipboard();
    vi.useFakeTimers();
    try {
      render(<Markdown>{CODE}</Markdown>);
      fireEvent.click(screen.getByRole('button', { name: '复制代码' }));
      await act(async () => {});
      expect(writeText).toHaveBeenCalledWith('const a = 1;\nconst b = 2;\n');
      const live = screen.getByText('已复制');
      expect(live.tagName).toBe('OUTPUT');
      act(() => {
        vi.advanceTimersByTime(2100);
      });
      expect(screen.queryByText('已复制')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('自动换行钮切换 data-wrap（aria-pressed 同步）', () => {
    render(<Markdown>{CODE}</Markdown>);
    const wrap = screen.getByRole('button', { name: '自动换行' });
    const block = screen.getByTestId('md-code-block');
    expect(block.getAttribute('data-wrap')).toBeNull();
    expect(wrap).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(wrap);
    expect(block).toHaveAttribute('data-wrap', 'on');
    expect(screen.getByRole('button', { name: '自动换行' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    fireEvent.click(screen.getByRole('button', { name: '自动换行' }));
    expect(screen.getByTestId('md-code-block').getAttribute('data-wrap')).toBeNull();
  });
});

describe('Markdown 表格（参照 Sqt）', () => {
  it('工具条恒显三钮：复制 Markdown / 下载 CSV / 预览表格；无全屏钮', () => {
    const { container } = render(<Markdown>{TABLE}</Markdown>);
    const table = screen.getByTestId('md-table');
    const labels = [...table.querySelectorAll('[data-markdown-table-toolbar] button')].map((b) =>
      b.getAttribute('aria-label'),
    );
    expect(labels).toEqual(['复制 Markdown', '下载 CSV', '预览表格']);
    expect(container.querySelector('[data-streamdown="table-fullscreen"]')).toBeNull();
    expect(table.querySelector('th')?.textContent).toBe('名称');
    expect([...table.querySelectorAll('tbody td')].map((td) => td.textContent)).toEqual([
      '甲',
      '1',
      '乙',
      '2',
    ]);
  });

  it('复制 Markdown：写剪贴板的是表格 Markdown 源文', async () => {
    const writeText = mockClipboard();
    render(<Markdown>{TABLE}</Markdown>);
    fireEvent.click(screen.getByRole('button', { name: '复制 Markdown' }));
    await act(async () => {});
    expect(writeText).toHaveBeenCalledTimes(1);
    const md = String(writeText.mock.calls[0]?.[0]);
    expect(md).toContain('| 名称 | 数量 |');
    expect(md).toContain('| 甲 | 1 |');
    expect(md).toContain('| 乙 | 2 |');
  });

  it('下载 CSV：文件名 table.csv、带 BOM 的 text/csv（表格软件直开不乱码）', async () => {
    let captured: Blob | undefined;
    const downloads: string[] = [];
    Object.assign(URL, {
      createObjectURL: (blob: Blob) => {
        captured = blob;
        return 'blob:mock-csv';
      },
      revokeObjectURL: () => {},
    });
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download);
    });
    render(<Markdown>{TABLE}</Markdown>);
    fireEvent.click(screen.getByRole('button', { name: '下载 CSV' }));
    expect(downloads).toEqual(['table.csv']);
    expect(captured).toBeInstanceOf(Blob);
    expect(captured?.type).toBe('text/csv');
    // 按字节读：readAsText 的解码会吞掉 BOM，验不出 BOM 是否真写进去
    const bytes = await new Promise<number[]>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve([...new Uint8Array(reader.result as ArrayBuffer)]);
      reader.onerror = () => reject(reader.error);
      reader.readAsArrayBuffer(captured as Blob);
    });
    expect(bytes.slice(0, 3)).toEqual([0xef, 0xbb, 0xbf]);
    const text = new TextDecoder().decode(new Uint8Array(bytes.slice(3)));
    expect(text).toContain('名称,数量');
    expect(text).toContain('甲,1');
  });

  it('预览表格：弹层放大看，Esc 收起；关闭钮同效', () => {
    render(<Markdown>{TABLE}</Markdown>);
    expect(screen.queryByTestId('md-table-preview')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '预览表格' }));
    const dialog = screen.getByTestId('md-table-preview');
    expect(dialog).toHaveAttribute('role', 'dialog');
    expect(dialog.querySelector('[data-streamdown="table-preview"] th')?.textContent).toBe('名称');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('md-table-preview')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '预览表格' }));
    fireEvent.click(screen.getByRole('button', { name: '关闭' }));
    expect(screen.queryByTestId('md-table-preview')).not.toBeInTheDocument();
  });
});

describe('Markdown 行内与块级排版', () => {
  it('行内码：等宽小字 + 内联码底色类；与块级代码分流', () => {
    const { container } = render(<Markdown>{'执行 `cargo build` 即可'}</Markdown>);
    const code = container.querySelector('p code');
    expect(code).not.toBeNull();
    expect(code?.textContent).toBe('cargo build');
    expect(code?.className).toContain('font-mono');
    expect(code?.className).toContain('mx-0.5');
    expect(container.querySelector('[data-testid="md-code-block"]')).toBeNull();
  });

  it('链接分流：http(s) 新窗口打开；非 http(s) 落不可点蓝字', () => {
    const { container } = render(
      <Markdown>{'[官网](https://example.com) 与 [锚](#sec) 与 [邮件](mailto:a@b.c)'}</Markdown>,
    );
    const a = container.querySelector<HTMLAnchorElement>('p a');
    expect(a?.getAttribute('href')?.startsWith('https://example.com')).toBe(true);
    expect(a).toHaveAttribute('title', 'https://example.com/');
    expect(a).toHaveAttribute('target', '_blank');
    expect(a).toHaveAttribute('rel', 'noreferrer');
    expect(container.querySelectorAll('p a')).toHaveLength(1);
    expect(container.querySelector('p span[title="#sec"]')?.textContent).toBe('锚');
    expect(container.querySelector('p span[title="mailto:a@b.c"]')?.textContent).toBe('邮件');
  });

  it('文件路径形态的链接预规整（参照 LYt / PYt）：裸相对路径不被拦成灰字「[blocked]」', () => {
    // rehype-harden 只放行可解析的 URL——`docs/a.md` 补 `./` 前缀后放行到链接
    // 组件（本项目无工作区文件查看器：落带路径 title 的不可点蓝字；harden 回写
    // 站内相对形态 `/docs/a.md`）
    const { container } = render(
      <Markdown>{'[文档](docs/a.md) / [清单](Cargo.toml) / [盘符](C:\\x\\y.md)'}</Markdown>,
    );
    expect(container.textContent).not.toContain('[blocked]');
    expect(container.querySelector('p span[title="/docs/a.md"]')?.textContent).toBe('文档');
    expect(container.querySelector('p span[title="/Cargo.toml"]')?.textContent).toBe('清单');
    expect(container.querySelector('p span[title="/C:/x/y.md"]')?.textContent).toBe('盘符');
  });

  it('链接 title 是解码后的可读地址（中文 / 空格不被百分号编码糊住）', () => {
    const { container } = render(
      <Markdown>
        {
          '[文档](<docs/调研 报告.md>) 与 [外链](https://example.com/a%20b) 与 [坏转义](docs/a%zz.md)'
        }
      </Markdown>,
    );
    const titles = [...container.querySelectorAll<HTMLElement>('p span[title], p a[title]')].map(
      (el) => el.getAttribute('title'),
    );
    expect(titles).toEqual(['/docs/调研 报告.md', 'https://example.com/a b', '/docs/a%zz.md']);
  });

  it('段落是无类名 <p>；根容器带 1.75 行高 + 字距（参照 tW 根类名）', () => {
    const { container } = render(<Markdown>{'第一段\n\n第二段'}</Markdown>);
    const p = container.querySelectorAll('p');
    expect(p).toHaveLength(2);
    expect(p[0]?.className).toBe('');
    expect(container.firstElementChild?.className).toContain('leading-[1.75]');
    expect(container.firstElementChild?.className).toContain('tracking-wide');
  });

  it('dense：根行高 1.5（用户气泡——参照气泡是纯文本行，不吃 Markdown 根的 1.75）', () => {
    const { container } = render(<Markdown dense>{'第一行\n\n第二行'}</Markdown>);
    expect(container.firstElementChild?.className).toContain('leading-[1.5]');
    expect(container.firstElementChild?.className).not.toContain('leading-[1.75]');
  });

  it('标题层级：h1 18px / h2 16px / h3 14px 半粗', () => {
    const { container } = render(<Markdown>{'# 一\n\n## 二\n\n### 三\n\n#### 四'}</Markdown>);
    const cls = (tag: string) => container.querySelector(tag)?.className ?? '';
    expect(cls('h1')).toContain('text-[18px]');
    expect(cls('h2')).toContain('text-[16px]');
    expect(cls('h3')).toContain('text-sm');
    expect(cls('h4')).toContain('text-sm');
    for (const tag of ['h1', 'h2', 'h3', 'h4']) expect(cls(tag)).toContain('font-semibold');
  });

  it('列表：ul 圆盘外置缩进、ol 内置十进制；加粗 font-medium', () => {
    const { container } = render(<Markdown>{'- 甲\n- 乙\n\n1. 一\n2. 二\n\n**重点**'}</Markdown>);
    const ul = container.querySelector('[data-streamdown="unordered-list"]');
    const ol = container.querySelector('[data-streamdown="ordered-list"]');
    expect(ul?.className).toContain('list-disc');
    expect(ul?.className).toContain('list-outside');
    expect(ol?.className).toContain('list-decimal');
    expect(ol?.className).toContain('list-inside');
    expect(container.querySelectorAll('li')).toHaveLength(4);
    expect(container.querySelector('strong')?.className).toContain('font-medium');
  });
});

describe('Markdown 模式分流', () => {
  it('流式期按「未写完的 Markdown」补全（未闭合加粗照常加粗）', () => {
    const { container } = render(<Markdown streaming>{'**结论正在'}</Markdown>);
    expect(container.querySelector('strong')?.textContent).toBe('结论正在');
  });

  it('完成态静态模式：未闭合标记按原文呈现', () => {
    const { container } = render(<Markdown>{'**未闭合'}</Markdown>);
    expect(container.querySelector('strong')).toBeNull();
    expect(container.querySelector('p')?.textContent).toBe('**未闭合');
  });
});

// ---- item 282 B-2：markdown adk-attachment://<uuid> 内部 scheme 内联附件图 ----

describe('Markdown adk-attachment:// 内联附件图（item 282 B-2）', () => {
  const UUID = '0f8fad5b-d9cb-469f-a165-70867728950e';
  const ATT_MD = `产物见下图：\n\n![裁剪结果](adk-attachment://${UUID})\n`;

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('sanitize 改写锁：adk-attachment://<uuid> 不被 sanitizer 剥——经字节通道渲染 blob 图并可放大', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) });
    vi.stubGlobal('fetch', fetchMock);
    const { container } = render(<Markdown>{ATT_MD}</Markdown>);
    await waitFor(() => {
      expect(screen.getByTestId('md-attachment-image')).toBeInTheDocument();
    });
    // 只对 UUID 形态 fetch `/api/files/{id}`
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(`/api/files/${UUID}`, { headers: undefined });
    const img = screen.getByTestId('md-attachment-image') as HTMLImageElement;
    expect(img.getAttribute('src')).toContain('blob:');
    expect(img).toHaveAttribute('alt', '裁剪结果');
    // 未被 sanitize/harden 剥成 [blocked] 或空壳
    expect(container.textContent).not.toContain('[blocked]');
    expect(screen.queryByTestId('md-attachment-failed')).not.toBeInTheDocument();
    // 点击开放大预览（复用 md-image-preview）；ESC 关闭
    fireEvent.click(screen.getByRole('button', { name: '打开图片预览 裁剪结果' }));
    const preview = screen.getByTestId('md-image-preview');
    expect(preview.querySelector('[data-testid="md-image-preview-img"]')).toHaveAttribute(
      'src',
      img.getAttribute('src'),
    );
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('md-image-preview')).not.toBeInTheDocument();
  });

  it('非 UUID 形态：不 fetch、不渲染图、可读占位不报错', async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    const { container } = render(
      <Markdown>{'![坏图](adk-attachment://not-a-uuid) 与 ![路径](adk-attachment://../etc/passwd)'}</Markdown>,
    );
    expect(fetchMock).not.toHaveBeenCalled();
    expect(container.querySelector('[data-testid="md-attachment-image"]')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getAllByTestId('md-attachment-failed')).toHaveLength(2);
    expect(screen.getByText(/坏图/)).toBeInTheDocument();
    expect(container.textContent).not.toContain('[blocked]');
  });

  it('fetch 失败（403 协作者墙等）：回落可读文本占位，不渲染图不破版', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, blob: () => Promise.reject() }));
    render(<Markdown>{ATT_MD}</Markdown>);
    await waitFor(() => {
      expect(screen.getByTestId('md-attachment-failed')).toBeInTheDocument();
    });
    expect(screen.getByTestId('md-attachment-failed')).toHaveTextContent('裁剪结果');
    expect(screen.queryByTestId('md-attachment-image')).not.toBeInTheDocument();
  });

  it('回放一致：同一正文卸载后重挂重建图表（纯文本落库——静态/流式两态同源）', async () => {
    const blob = new Blob(['png-bytes'], { type: 'image/png' });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, blob: () => Promise.resolve(blob) });
    vi.stubGlobal('fetch', fetchMock);
    const first = render(<Markdown>{ATT_MD}</Markdown>);
    await waitFor(() => {
      expect(screen.getByTestId('md-attachment-image')).toBeInTheDocument();
    });
    const firstSrc = screen.getByTestId('md-attachment-image').getAttribute('src');
    first.unmount();
    // 回放 = 同一正文字符串重新渲染（无任何额外元数据）
    render(<Markdown>{ATT_MD}</Markdown>);
    await waitFor(() => {
      expect(screen.getByTestId('md-attachment-image')).toBeInTheDocument();
    });
    expect(screen.getByTestId('md-attachment-image').getAttribute('src')).toBe(firstSrc);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    // 流式态同样可渲染（逐词浮现插件不吞图）
    cleanup();
    render(<Markdown streaming>{ATT_MD}</Markdown>);
    await waitFor(() => {
      expect(screen.getByTestId('md-attachment-image')).toBeInTheDocument();
    });
  });

  it('普通外链图片保持既有形态（不走附件通道、不 fetch）', () => {
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    const { container } = render(<Markdown>{'![普通图](https://example.com/a.png)'}</Markdown>);
    expect(fetchMock).not.toHaveBeenCalled();
    expect(container.querySelector('img[data-streamdown="image"]')).toHaveAttribute(
      'src',
      'https://example.com/a.png',
    );
    expect(screen.queryByTestId('md-attachment-image')).not.toBeInTheDocument();
  });
});

describe('Markdown 流式逐词浮现（参照 streamingReveal）', () => {
  /** 正文里的浮现标记 → 「文本:状态」（文档顺序） */
  const marks = (container: HTMLElement) =>
    [...container.querySelectorAll('[data-zcode-reveal]')].map(
      (el) => `${el.textContent}:${el.getAttribute('data-zcode-reveal')}`,
    );

  it('流式：每个词 / 中日文单字包成带延迟的 span，随延迟依次淡入', () => {
    const { container } = render(<Markdown streaming>{'Hello 你好'}</Markdown>);
    expect(marks(container)).toEqual(['Hello:new', '你:new', '好:new']);
    const delays = [...container.querySelectorAll<HTMLElement>('[data-zcode-reveal="new"]')].map(
      (el) => el.style.getPropertyValue('--zcode-reveal-delay'),
    );
    expect(delays).toHaveLength(3);
    expect(delays[0]).toBe('0.0ms');
    // 延迟逐单元递增
    expect(delays.map((d) => Number.parseFloat(d))).toEqual(
      delays.map((d) => Number.parseFloat(d)).sort((a, b) => a - b),
    );
    // 正文文字不变（span 不改变文本内容）
    expect(container.querySelector('p')?.textContent).toBe('Hello 你好');
  });

  it('续写：已浮现的词落 settled、去延迟，只标新到的词', () => {
    const { container, rerender } = render(<Markdown streaming>{'Hello world'}</Markdown>);
    rerender(<Markdown streaming>{'Hello world again'}</Markdown>);
    expect(marks(container)).toEqual(['Hello:settled', 'world:settled', 'again:new']);
  });

  it('完成态不挂浮现插件：span 全部撤掉，整段静态呈现', () => {
    const { container, rerender } = render(<Markdown streaming>{'Hello world'}</Markdown>);
    expect(marks(container)).toHaveLength(2);
    rerender(<Markdown>{'Hello world'}</Markdown>);
    expect(container.querySelectorAll('[data-zcode-reveal]')).toHaveLength(0);
    expect(container.querySelector('p')?.innerHTML).toBe('Hello world');
  });

  it('代码块内部不切分（只切正文）', () => {
    const { container } = render(
      <Markdown streaming>{'运行：\n\n```sh\nnpm install\n```'}</Markdown>,
    );
    const code = container.querySelector('[data-testid="md-code-block"]');
    expect(code?.querySelectorAll('[data-zcode-reveal]')).toHaveLength(0);
    expect(marks(container)).toEqual(['运:new', '行:new', '：:new']);
  });
});

// ---- 数学公式（@streamdown/math · KaTeX）+ Mermaid 图（@streamdown/mermaid） ----

describe('Markdown 数学公式（@streamdown/math · KaTeX）', () => {
  it('行内公式 $...$ 渲染 .katex（不残留 $ 定界符）', () => {
    const { container } = render(<Markdown>{'质能方程 $E = mc^2$ 成立'}</Markdown>);
    expect(container.querySelector('.katex')).not.toBeNull();
    expect(container.textContent).not.toContain('$');
  });

  it('块级公式 $$...$$ 渲染 .katex-display', () => {
    const { container } = render(
      <Markdown>{'$$\n\\int_0^1 x^2\\,dx = \\frac{1}{3}\n$$'}</Markdown>,
    );
    expect(container.querySelector('.katex-display')).not.toBeNull();
    expect(container.querySelector('.katex-error')).toBeNull();
  });

  it('流式期公式内部不做逐词浮现（.katex 内无 reveal 包裹）', () => {
    const { container } = render(<Markdown streaming>{'质能方程 $E = mc^2$ 成立'}</Markdown>);
    const katex = container.querySelector('.katex');
    expect(katex).not.toBeNull();
    expect(katex?.querySelectorAll('[data-zcode-reveal]')).toHaveLength(0);
  });
});

describe('Markdown Mermaid 图（@streamdown/mermaid）', () => {
  const DIAGRAM = '```mermaid\ngraph LR\n  A --> B\n```';
  it('mermaid 块走 Streamdown 图表卡片（不走我们的代码块卡片；下载按 ZCode 面板关闭）', () => {
    const { container } = render(<Markdown>{DIAGRAM}</Markdown>);
    // 我们的代码块卡片不出（无「自动换行」钮——那是 MdCodeBlock 的专属操作）
    expect(screen.queryByRole('button', { name: '自动换行' })).toBeNull();
    // 图表卡片（jsdom 里 Mermaid 渲染异步进行——先呈装载骨架卡）：源码不以
    // 代码块形态铺出，卡片容器（带转圈的骨架）在位；头部语言标签与操作
    // （放大查看 / 复制源码）经真机核对，jsdom 异步态不锁
    expect(container.textContent).not.toContain('graph LR');
    expect(container.querySelector('.border-border .animate-spin')).not.toBeNull();
  });
});
