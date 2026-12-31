/**
 * Markdown 渲染（对齐参照实现 tW：Streamdown 根 + 一套组件覆写）。
 *
 * 根：Streamdown 自带 `space-y-4 whitespace-normal [&>*:first-child]:mt-0
 * [&>*:last-child]:mb-0`，叠加参照实现的 `text-ui-base leading-[1.75]
 * tracking-wide`——块级间距 16px，段落是无类名 `<p>`（行高 1.75）。
 * 模式：流式期 `streaming`（parseIncompleteMarkdown 开），完成态 `static`
 * （参照实现同款——完成文本不再按「未写完的 Markdown」补全）。
 *
 * 元素类名逐条同源搬用（标题/列表/引用/行内码/链接/图片），差异只在令牌名
 * （参照实现的 foreground-subtlest / subtle → 本项目 --muted / --muted-light）。
 *
 * 代码块（yXt + rC + oC）：描边卡片 + 头行（文件类型图标 + 小写语言标签 +
 * 右侧「自动换行 / 复制代码」两钮）+ 高亮正文。参照实现**没有**下载钮、行号、
 * 限高滚动、折叠——Streamdown 的这几项默认能力全部关掉，只留换行与复制。
 *
 * 语法高亮：@streamdown/code 插件（shiki，github-light / github-dark 主题对与
 * 参照实现一致；深色令牌随应用主题切换——见 index.css 的 @custom-variant dark）。
 *
 * 表格（Sqt）：工具条恒显（复制 Markdown / 下载 CSV / 预览表格），卡片式表格
 * 只留行分隔线（无竖线），超宽时隐藏原生滚动条、两侧内阴影提示 + 悬停显形
 * 的自绘滚动条，预览弹层放大看。
 *
 * 流式逐词浮现（gXt：streamingRevealRehypePlugin）：流式期在 rehype 链末尾
 * 追加插件，把新到的词 / 中日文单字包成带延迟的 span，由 index.css 的
 * @starting-style 透明起步淡入（见 utils/streamingReveal）。
 */
import {
  createElement,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ComponentType,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import {
  CodeBlock,
  CodeBlockCopyButton,
  Streamdown,
  defaultComponents,
  defaultRehypePlugins,
  extractTableDataFromElement,
  tableDataToCSV,
  tableDataToMarkdown,
  type Components,
  type ExtraProps,
} from 'streamdown';
import { code as codePlugin } from '@streamdown/code';
import { createMermaidPlugin } from '@streamdown/mermaid';
import { createMathPlugin } from '@streamdown/math';
import 'katex/dist/katex.min.css';
import {
  Icon,
  ICON_BRACES,
  ICON_CHECK,
  ICON_CLOSE,
  ICON_CODE,
  ICON_COPY,
  ICON_DATABASE,
  ICON_DOWNLOAD,
  ICON_FILE_CODE,
  ICON_FILE_TEXT,
  ICON_MAXIMIZE,
  ICON_TERMINAL,
  ICON_WRAP,
} from '@/components/icons';
import { createStreamingReveal } from '@/utils/streamingReveal';
import { copyText } from '@/utils/clipboard';
import { useAttachmentBlob } from '@/utils/useAttachmentBlob';
import { msg } from '@/feedback';

/** 幽灵图标钮（参照实现 Button ghost + icon-md：size-7 / rounded-lg / 图标 14px）。 */
const ICON_BTN =
  'inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[8px] text-[var(--text)] transition-colors outline-none select-none hover:bg-[var(--hover)] focus-visible:ring-2 focus-visible:ring-[var(--accent)] [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*=size-])]:size-3.5';

/** 剥离 react-markdown 的 node 属性（hast 节点不落 DOM）。 */
function domProps<T extends object>(props: T): Record<string, unknown> {
  const { node, ...rest } = props as T & { node?: unknown };
  void node;
  return rest as Record<string, unknown>;
}

/** React 子节点 → 纯文本（代码块取源码用：字符串 / 数组 / 元素递归）。 */
function textOf(node: ReactNode): string {
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(textOf).join('');
  if (typeof node === 'object' && 'props' in node)
    return textOf((node as { props: { children?: ReactNode } }).props.children);
  return '';
}

function downloadText(filename: string, text: string, mime: string) {
  // CSV 前置 BOM——表格软件直开不乱码
  const blob = new Blob([mime.startsWith('text/csv') ? `\uFEFF${text}` : text], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/* ════════════ 链接地址预规整 ════════════ */

/** hast 节点的结构子集（免引 @types/hast——插件只读 tagName / properties）。 */
interface HastNode {
  type: string;
  tagName?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
}

const DRIVE_PATH = /^[a-zA-Z]:[\\/]/;
const URL_SCHEME = /^[a-zA-Z][a-zA-Z\d+.-]*:/;
const FILE_EXT = /\.[A-Za-z0-9]{1,8}$/;

/* ── adk-attachment:// 内部 scheme（item 282 B-2，wire 零改动）──────────────
 * 模型在正文写 `![标签](adk-attachment://<uuid>)`（与用户贴图 InlineData 的
 * uri 同 scheme）。Streamdown 默认 rehype 链的 sanitize 只放行
 * http/https/…/streamdown 协议——`adk-attachment:` 会被剥；故在链前预插件
 * （rehypeFileHrefs）把 img[src] 改写为相对路径 `./__adk-attachment/<uuid>`
 * 过 sanitize/harden（harden 归一为 `/__adk-attachment/<uuid>`），MdImage 再
 * 识别该内部前缀走共享字节通道 useAttachmentBlob（Bearer fetch → blob URL）。
 * 仅合法 UUID 才 fetch；其余形态（非 UUID 注入）改写为哨兵、不 fetch 不渲染图。 */
const ATTACHMENT_SCHEME = 'adk-attachment://';
const ATTACHMENT_SCHEME_RE = /^adk-attachment:\/\//i;
/** 预插件改写用前缀（`./` 过 harden 的相对路径放行口） */
const ATTACHMENT_REWRITE_PREFIX = './__adk-attachment/';
/** harden 归一后的站内绝对形态（MdImage 识别用） */
const ATTACHMENT_PROXY_PREFIX = '/__adk-attachment/';
/** 非 UUID 形态的哨兵 token（识别为附件前缀但不 fetch → 可读占位） */
const ATTACHMENT_INVALID_TOKEN = '__invalid__';
const ATTACHMENT_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** img[src] 的内部附件前缀解析：命中返回 token（UUID 或哨兵），否则 null。 */
function attachmentTokenOfSrc(src: string): string | null {
  const prefix = src.startsWith(ATTACHMENT_PROXY_PREFIX)
    ? ATTACHMENT_PROXY_PREFIX
    : src.startsWith(ATTACHMENT_REWRITE_PREFIX)
      ? ATTACHMENT_REWRITE_PREFIX
      : null;
  if (!prefix) return null;
  return src.slice(prefix.length).split(/[?#]/)[0] ?? '';
}

/** react-markdown 会把地址里的反斜杠做百分号编码（`C:\x` → `C:%5Cx`）——判定
 *  按还原后的源文形态做（参照 iYt 的地址还原）。 */
function decodeBackslashes(href: string): string {
  return href.replaceAll('%5C', '\\').replaceAll('%5c', '\\');
}

/** 文件路径形态的链接地址（参照 IYt）：无协议、无 `/` `#` 起头的相对路径，且含
 *  目录分隔符或带扩展名（`docs/a.md` / `Cargo.toml`）；Windows 盘符路径同归。 */
function isFileHref(href: string): boolean {
  const raw = decodeBackslashes(href);
  if (DRIVE_PATH.test(raw)) return true;
  if (URL_SCHEME.test(raw) || raw.startsWith('#') || raw.startsWith('/')) return false;
  return raw.includes('/') || raw.includes('\\') || FILE_EXT.test(raw);
}

/** 规整（参照 PYt）：Windows 盘符路径转 `/C:/…`（否则 `C:` 被当成协议拦下）；裸
 *  相对路径补 `./` 前缀——rehype-harden 只放行可解析的 URL，裸相对路径会被它
 *  换成灰字「[blocked]」（参照实现的文件引用 chip 链路同样以 `./` 形态起头）。 */
function normalizeFileHref(href: string): string {
  const raw = decodeBackslashes(href);
  if (DRIVE_PATH.test(raw)) return `/${raw.replaceAll('\\', '/')}`;
  if (
    /^file:\/\//i.test(raw) ||
    raw.startsWith('./') ||
    raw.startsWith('/') ||
    raw.startsWith('#') ||
    raw.startsWith('../') ||
    URL_SCHEME.test(raw)
  ) {
    return href;
  }
  return `./${href}`;
}

/** rehype 插件：跑在默认插件链（含 sanitize/harden）之前，规整 a[href] /
 *  img[src]；并把 img 的 adk-attachment:// 内部 scheme 改写为可过 sanitize 的
 *  相对路径（仅 UUID 形态保留 token，其余落哨兵）。 */
function rehypeFileHrefs() {
  const walk = (node: HastNode) => {
    const attr = node.tagName === 'a' ? 'href' : node.tagName === 'img' ? 'src' : null;
    const value = attr ? node.properties?.[attr] : undefined;
    if (attr && typeof value === 'string') {
      if (node.tagName === 'img' && ATTACHMENT_SCHEME_RE.test(value)) {
        const rest = value.slice(ATTACHMENT_SCHEME.length).trim();
        node.properties = {
          ...node.properties,
          [attr]: `${ATTACHMENT_REWRITE_PREFIX}${
            ATTACHMENT_UUID.test(rest) ? rest : ATTACHMENT_INVALID_TOKEN
          }`,
        };
      } else if (isFileHref(value)) {
        node.properties = { ...node.properties, [attr]: normalizeFileHref(value) };
      }
    }
    node.children?.forEach(walk);
  };
  return (tree: HastNode) => {
    walk(tree);
  };
}

/** 默认 rehype 插件组（raw / sanitize / harden…）前置本插件的稳定引用
 * （Streamdown 按引用记忆插件链）。 */
const MD_REHYPE_PLUGINS = [rehypeFileHrefs, ...Object.values(defaultRehypePlugins)];
/** Streamdown 自带的外链确认弹层关闭（参照 lYt——链接组件已整体覆写）。 */
const MD_LINK_SAFETY = { enabled: false };

/** Mermaid 图表配置（参照实现 TRe：securityLevel strict / theme base + 设计令牌
 *  取色 / 14px 字号——图表节点配色随应用主题）。每次渲染现取 getComputedStyle：
 *  深色主题切换后新渲染的图即新配色。 */
function mermaidConfig() {
  const css = getComputedStyle(document.documentElement);
  const tok = (name: string, fallback: string) => css.getPropertyValue(name).trim() || fallback;
  const card = tok('--card', '#ffffff');
  const elevated = tok('--bg-elevated', '#eef1f7');
  const text = tok('--text', '#1e2a38');
  const muted = tok('--muted', '#5d6d84');
  const border = tok('--border', '#d8dfe9');
  const accentDim = tok('--accent-dim', 'rgba(2,132,199,0.08)');
  return {
    startOnLoad: false,
    securityLevel: 'strict' as const,
    suppressErrorRendering: true,
    theme: 'base' as const,
    fontFamily: tok(
      '--font-sans',
      "system-ui, -apple-system, 'Segoe UI', Roboto, 'PingFang SC', 'Microsoft YaHei', sans-serif",
    ),
    themeVariables: {
      actorBkg: card,
      actorBorder: border,
      actorTextColor: text,
      background: 'transparent',
      clusterBkg: elevated,
      clusterBorder: border,
      edgeLabelBackground: card,
      fontSize: '14px',
      lineColor: muted,
      mainBkg: elevated,
      nodeBorder: border,
      nodeTextColor: text,
      noteBkgColor: accentDim,
      noteTextColor: text,
      primaryBorderColor: border,
      primaryColor: elevated,
      primaryTextColor: text,
      secondaryBorderColor: border,
      secondaryColor: accentDim,
      secondaryTextColor: text,
      signalColor: muted,
      signalTextColor: muted,
      tertiaryBorderColor: border,
      tertiaryColor: card,
      tertiaryTextColor: text,
      textColor: text,
    },
  };
}

/** 插件组：代码高亮 + Mermaid 图 + KaTeX 公式（@streamdown/mermaid · math——
 *  Streamdown 官方插件，plugins prop 消费；math 的 remark/rehype 插件由核心
 *  自动接入链尾）。Mermaid 配置按渲染取令牌（见 mermaidConfig）。 */
const MD_PLUGINS = {
  code: codePlugin,
  mermaid: createMermaidPlugin({ config: mermaidConfig() }),
  // 单行 $ 数学开（参照实证：ZCode 渲染包内同款插件工厂以 {singleDollarTextMath:!0}
  // 实例化——行内 $...$ 是模型输出里最常见的公式形态）
  math: createMathPlugin({ singleDollarTextMath: true }),
};
/** 界面文案（参照 codeBlock.mermaid.* 中文文案对齐）。 */
const MD_TRANSLATIONS = {
  copied: '已复制',
  copyCode: '复制代码',
  viewFullscreen: '放大查看',
  exitFullscreen: '关闭预览',
  zoomIn: '放大',
  zoomOut: '缩小',
  resetView: '重置缩放',
  mermaidAriaLabel: 'Mermaid 图表',
  errorMermaid: 'Mermaid 图表渲染失败',
  downloadDiagram: '下载图片',
  downloadDiagramAsSvg: '下载 SVG',
  downloadDiagramAsPng: '下载 PNG',
  downloadDiagramAsMmd: '下载 MMD 源码',
  mermaidFormatSvg: 'SVG',
  mermaidFormatPng: 'PNG',
  mermaidFormatMmd: 'MMD',
};

/* ══════════════ 行内码 ══════════════ */

function MdInlineCode(props: ComponentProps<'code'> & ExtraProps) {
  const { className, ...rest } = domProps(props) as ComponentProps<'code'>;
  return (
    <code
      {...rest}
      className={`mx-0.5 rounded-[6px] bg-[var(--inline-code)] px-1.5 py-0.5 font-mono text-xs${
        className ? ` ${className}` : ''
      }`}
    />
  );
}

/* ══════════════ 代码块 ══════════════ */

/** 语言 → 文件类型图标（参照实现用文件图标集 img；此处按语言族落 lucide 线稿）。 */
const FILE_ICONS: [RegExp, ReactNode][] = [
  [/^(?:bash|sh|zsh|shell|shellscript|console|powershell|ps1|cmd|bat)$/, ICON_TERMINAL],
  [/^(?:json|json5|jsonc|jsonl)$/, ICON_BRACES],
  [/^(?:sql|mysql|postgres|postgresql|plsql|sqlite)$/, ICON_DATABASE],
  [/^(?:html|xml|svg|vue)$/, ICON_CODE],
  [/^(?:md|markdown|mdx|mdc|text|txt|plaintext|adoc|asciidoc)$/, ICON_FILE_TEXT],
];

function MdCodeBlock(props: { code: string; language: string }) {
  const [wrapped, setWrapped] = useState(false);
  const lang = props.language.toLowerCase();
  const icon = FILE_ICONS.find(([re]) => re.test(lang))?.[1] ?? ICON_FILE_CODE;
  return (
    <div
      data-testid="md-code-block"
      data-language={lang}
      data-wrap={wrapped ? 'on' : undefined}
      className="md-code my-4 w-full overflow-hidden rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] text-[var(--text)]"
    >
      <div className="flex items-center justify-between gap-3 py-2 pl-3 pr-2 text-sm">
        <div className="flex min-w-0 items-center gap-2">
          <Icon className="size-4 shrink-0 text-[var(--muted)]">{icon}</Icon>
          <span className="select-none truncate font-mono lowercase">{lang || 'text'}</span>
        </div>
        <div className="-my-1 -mr-1 ml-auto flex items-center gap-1">
          <button
            type="button"
            aria-label="自动换行"
            aria-pressed={wrapped}
            title="自动换行"
            data-testid="md-code-wrap"
            onClick={() => setWrapped((v) => !v)}
            className={ICON_BTN}
          >
            <Icon>{ICON_WRAP}</Icon>
          </button>
          <CodeBlockCopyButton
            code={props.code}
            aria-label="复制代码"
            title="复制代码"
            className={ICON_BTN}
          />
        </div>
      </div>
      <CodeBlock code={props.code} language={lang} lineNumbers={false} />
    </div>
  );
}

/* ══════════════ 表格 ══════════════ */

const TABLE_CELL =
  'min-w-16 max-w-md border-b border-[var(--border)] px-3 py-2 whitespace-normal break-words';

function MdTh(props: ComponentProps<'th'> & ExtraProps) {
  return (
    <th
      {...(domProps(props) as ComponentProps<'th'>)}
      className={`${TABLE_CELL} text-left font-normal text-[var(--muted)]`}
    />
  );
}
function MdTd(props: ComponentProps<'td'> & ExtraProps) {
  return (
    <td
      {...(domProps(props) as ComponentProps<'td'>)}
      className={`${TABLE_CELL} align-top text-[var(--text)]`}
    />
  );
}
function MdTr(props: ComponentProps<'tr'> & ExtraProps) {
  return (
    <tr
      {...(domProps(props) as ComponentProps<'tr'>)}
      className="transition-colors last:[&>td]:border-b-0 hover:bg-[var(--hover)]"
    />
  );
}

interface ScrollState {
  scrollable: boolean;
  left: boolean;
  right: boolean;
  /** 自绘滚动条滑块宽度占比 / 左移占比 */
  thumb: number;
  pos: number;
}
const SCROLL_IDLE: ScrollState = { scrollable: false, left: false, right: false, thumb: 1, pos: 0 };

/** 模态遮罩（portal 到 body——虚拟滚动行容器带 transform，行内 fixed 会被劫持）。 */
function ModalOverlay(props: {
  label: string;
  testId: string;
  onClose(): void;
  children: ReactNode;
}) {
  const { onClose } = props;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [onClose]);
  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={props.label}
      data-testid={props.testId}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-sm"
      onClick={props.onClose}
    >
      {props.children}
    </div>,
    document.body,
  );
}

function MdTable(props: ComponentProps<'table'> & ExtraProps) {
  const { children, ...rest } = domProps(props) as ComponentProps<'table'>;
  const scrollerRef = useRef<HTMLDivElement>(null);
  const trackRef = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState<ScrollState>(SCROLL_IDLE);
  const [preview, setPreview] = useState(false);
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    },
    [],
  );

  const sync = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const max = el.scrollWidth - el.clientWidth;
    const scrollable = max > 1;
    setScroll((prev) => {
      const next: ScrollState = {
        scrollable,
        left: scrollable && el.scrollLeft > 1,
        right: scrollable && el.scrollLeft < max - 1,
        thumb: scrollable ? Math.max(0.05, el.clientWidth / el.scrollWidth) : 1,
        pos: scrollable ? el.scrollLeft / el.scrollWidth : 0,
      };
      return prev.scrollable === next.scrollable &&
        prev.left === next.left &&
        prev.right === next.right &&
        prev.thumb === next.thumb &&
        prev.pos === next.pos
        ? prev
        : next;
    });
  }, []);

  // 挂载后首测走 rAF（渲染提交后量）；容器/表格尺寸变化由 ResizeObserver 跟踪
  // （流式补全单元格、栏宽变化都会改变滚动宽度）
  useEffect(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const raf = window.requestAnimationFrame(sync);
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(sync);
      ro.observe(el);
      if (el.firstElementChild) ro.observe(el.firstElementChild);
    }
    return () => {
      window.cancelAnimationFrame(raf);
      ro?.disconnect();
    };
  }, [sync]);

  const data = () => {
    const table = scrollerRef.current?.querySelector('table');
    return table ? extractTableDataFromElement(table) : null;
  };
  const copyMarkdown = () => {
    const d = data();
    if (!d) return;
    void copyText(tableDataToMarkdown(d)).then((ok) => {
      if (!ok) {
        msg.error('复制失败，请手动复制');
        return;
      }
      msg.success('已复制');
      setCopied(true);
      if (timerRef.current) clearTimeout(timerRef.current);
      timerRef.current = setTimeout(() => setCopied(false), 2000);
    });
  };
  const downloadCsv = () => {
    const d = data();
    if (d) downloadText('table.csv', tableDataToCSV(d), 'text/csv');
  };
  // 自绘滚动条拖拽：滑块中心跟随指针 → scrollLeft
  const dragStart = (e: ReactPointerEvent<HTMLDivElement>) => {
    const track = trackRef.current;
    const el = scrollerRef.current;
    if (!track || !el || e.button !== 0) return;
    e.preventDefault();
    track.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const r = track.getBoundingClientRect();
      const max = el.scrollWidth - el.clientWidth;
      const thumbW = r.width * (max > 0 ? el.clientWidth / el.scrollWidth : 1);
      const ratio = (ev.clientX - r.left - thumbW / 2) / Math.max(1, r.width - thumbW);
      el.scrollLeft = Math.max(0, Math.min(1, ratio)) * max;
    };
    move(e.nativeEvent);
    const up = () => {
      track.removeEventListener('pointermove', move);
      track.removeEventListener('pointerup', up);
      track.removeEventListener('pointercancel', up);
    };
    track.addEventListener('pointermove', move);
    track.addEventListener('pointerup', up);
    track.addEventListener('pointercancel', up);
  };

  return (
    <div className="my-0 flex min-w-0 flex-col gap-2" data-testid="md-table">
      <div data-markdown-table-toolbar="" className="flex items-center justify-end gap-1">
        <button
          type="button"
          aria-label="复制 Markdown"
          title="复制 Markdown"
          data-copied={copied || undefined}
          onClick={copyMarkdown}
          className={ICON_BTN}
        >
          <Icon>{copied ? ICON_CHECK : ICON_COPY}</Icon>
        </button>
        <button
          type="button"
          aria-label="下载 CSV"
          title="下载 CSV"
          onClick={downloadCsv}
          className={ICON_BTN}
        >
          <Icon>{ICON_DOWNLOAD}</Icon>
        </button>
        <button
          type="button"
          aria-label="预览表格"
          title="预览表格"
          onClick={() => setPreview(true)}
          className={ICON_BTN}
        >
          <Icon>{ICON_MAXIMIZE}</Icon>
        </button>
      </div>
      <div data-markdown-table-frame="" className="group/markdown-table-frame relative w-full">
        <div className="w-max min-w-full">
          <div className="relative w-full overflow-hidden rounded-[var(--radius)] border border-[var(--border)]">
            <div
              ref={scrollerRef}
              onScroll={sync}
              className="w-full overflow-x-auto overflow-y-visible [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
            >
              <table
                {...rest}
                data-streamdown="table"
                className="w-max min-w-full border-separate border-spacing-0 text-sm"
              >
                {children}
              </table>
            </div>
            {/* 可滚动一侧的内阴影提示 */}
            <div
              aria-hidden="true"
              data-markdown-table-edge-shadow="left"
              className={`pointer-events-none absolute inset-y-0 left-0 z-10 w-6 rounded-l-[var(--radius)] shadow-[inset_12px_0_12px_-12px_rgba(0,0,0,0.15)]${scroll.left ? '' : ' hidden'}`}
            />
            <div
              aria-hidden="true"
              data-markdown-table-edge-shadow="right"
              className={`pointer-events-none absolute inset-y-0 right-0 z-10 w-6 rounded-r-[var(--radius)] shadow-[inset_-12px_0_12px_-12px_rgba(0,0,0,0.15)]${scroll.right ? '' : ' hidden'}`}
            />
          </div>
        </div>
        {/* 自绘滚动条：占位恒在（显隐不挤动布局），表格可滚时悬停显形 */}
        <div
          aria-hidden="true"
          data-markdown-table-virtual-scroll-visible={scroll.scrollable ? 'true' : 'false'}
          className={`pointer-events-none py-1 opacity-0 transition-opacity duration-200 ease-out motion-reduce:transition-none${
            scroll.scrollable
              ? ' group-hover/markdown-table-frame:pointer-events-auto group-hover/markdown-table-frame:opacity-100'
              : ' invisible'
          }`}
        >
          <div
            ref={trackRef}
            data-markdown-table-virtual-scroll-track=""
            onPointerDown={dragStart}
            className="mt-1 h-3.5 w-full touch-none rounded-full bg-[var(--text)]/[0.06]"
          >
            <div
              className="h-3 rounded-full bg-[var(--text)]/20 transition-colors hover:bg-[var(--text)]/40"
              style={{ width: `${scroll.thumb * 100}%`, marginInlineStart: `${scroll.pos * 100}%` }}
            />
          </div>
        </div>
      </div>
      {preview ? (
        <ModalOverlay label="表格预览" testId="md-table-preview" onClose={() => setPreview(false)}>
          <div
            className="relative flex max-h-[calc(100vh-2rem)] w-max max-w-[calc(100vw-2rem)] flex-col gap-3 overflow-hidden rounded-[16px] border border-[var(--border)] bg-[var(--bg-overlay)] p-4 shadow-[var(--shadow-lg)] md:min-w-[640px] lg:min-w-[720px]"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex flex-col gap-1 pr-8">
              <span className="text-sm font-medium text-[var(--text)]">表格预览</span>
              <span className="text-sm text-[var(--muted)]">在更大的可滚动视图中查看表格。</span>
            </div>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => setPreview(false)}
              className="absolute right-3 top-3 inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[8px] text-[var(--muted)] transition-colors hover:bg-[var(--hover)] hover:text-[var(--text)] [&_svg]:size-4"
            >
              <Icon>{ICON_CLOSE}</Icon>
            </button>
            <div className="min-h-0 overflow-auto rounded-[var(--radius)] border border-[var(--border)] bg-[var(--bg)]">
              <table
                data-streamdown="table-preview"
                className="w-max min-w-full border-separate border-spacing-0 text-sm [&_th]:sticky [&_th]:top-0 [&_th]:z-10 [&_th]:bg-[var(--bg)]"
              >
                {children}
              </table>
            </div>
          </div>
        </ModalOverlay>
      ) : null}
    </div>
  );
}

/* ══════════════ 链接 / 图片 ══════════════ */

const LINK_CLASS =
  'wrap-anywhere text-sm font-medium text-[var(--accent)] no-underline decoration-dotted underline-offset-4 hover:underline';

/** 地址的展示形态（title 悬浮用）：地址经百分号编码（中文 / 空格 / 反斜杠），
 *  解码回源文可读形态；解码失败（残缺转义）回落原串。 */
function displayHref(href: string): string {
  try {
    return decodeURI(href);
  } catch {
    return href;
  }
}

function MdLink(props: ComponentProps<'a'> & ExtraProps) {
  const { href, children, ...rest } = domProps(props) as ComponentProps<'a'>;
  const className = LINK_CLASS;
  const title = href ? displayHref(href) : undefined;
  if (href && /^https?:\/\//i.test(href))
    return (
      <a {...rest} href={href} title={title} target="_blank" rel="noreferrer" className={className}>
        {children}
      </a>
    );
  // 非 http(s)（相对路径等）：参照实现落不可点的蓝字 span（title 带路径）
  return (
    <span title={title} className={className}>
      {children}
    </span>
  );
}

function MdImage(props: ComponentProps<'img'> & ExtraProps) {
  const src = typeof props.src === 'string' ? props.src : '';
  const token = src ? attachmentTokenOfSrc(src) : null;
  if (token !== null) return <MdAttachmentImage {...props} token={token} />;
  return <MdPlainImage {...props} />;
}

/** 普通 markdown 图片：缩放按钮 + ModalOverlay 预览（既有形态，不变）。 */
function MdPlainImage(props: ComponentProps<'img'> & ExtraProps) {
  const { src, alt, className, ...rest } = domProps(props) as ComponentProps<'img'>;
  const [zoom, setZoom] = useState(false);
  const imgClass =
    'h-auto max-h-90 max-w-full rounded-[var(--radius)] border border-[var(--border)] bg-[var(--bg)] object-cover';
  return (
    <>
      <button
        type="button"
        aria-label="打开图片预览"
        data-markdown-image-trigger=""
        className="my-4 block w-fit max-w-1/2 cursor-zoom-in overflow-hidden rounded-[var(--radius)] outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
        onClick={() => setZoom(true)}
      >
        <img
          {...rest}
          src={src}
          alt={alt ?? ''}
          draggable={false}
          loading="lazy"
          data-streamdown="image"
          className={className ? `${imgClass} ${className}` : imgClass}
        />
      </button>
      {zoom ? (
        <ModalOverlay label="图片预览" testId="md-image-preview" onClose={() => setZoom(false)}>
          <img
            src={src}
            alt={alt ?? ''}
            data-testid="md-image-preview-img"
            className="max-h-[85vh] max-w-[85vw] cursor-default rounded-[var(--radius)] object-contain shadow-[0_8px_40px_rgba(0,0,0,0.6)]"
            onClick={(e) => e.stopPropagation()}
          />
        </ModalOverlay>
      ) : null}
    </>
  );
}

/**
 * adk-attachment:// 内联附件图（item 282 B-2）：token 经共享字节通道
 * useAttachmentBlob 拉 `/api/files/{id}`（Bearer）→ blob URL → 复用普通图片的
 * 缩放按钮 + ModalOverlay（md-image-preview）。仅合法 UUID 才 fetch；加载中
 * 小占位（md-attachment-loading）；非法 token / fetch 失败（403 协作者墙等）
 * 回落可读文本占位（md-attachment-failed）不破版。
 */
function MdAttachmentImage(props: ComponentProps<'img'> & ExtraProps & { token: string }) {
  const { token, alt } = props;
  const {
    src: _src,
    alt: _alt,
    className,
    token: _token,
    ...rest
  } = domProps(props) as ComponentProps<'img'> & { token?: string };
  void _src;
  void _alt;
  void _token;
  const valid = ATTACHMENT_UUID.test(token);
  const { url, failed } = useAttachmentBlob(valid ? token : undefined);
  const [zoom, setZoom] = useState(false);
  const altText = alt ?? '';
  const imgClass =
    'h-auto max-h-90 max-w-full rounded-[var(--radius)] border border-[var(--border)] bg-[var(--bg)] object-cover';
  if (url) {
    return (
      <>
        <button
          type="button"
          aria-label={`打开图片预览 ${altText}`}
          data-markdown-image-trigger=""
          className="my-4 block w-fit max-w-1/2 cursor-zoom-in overflow-hidden rounded-[var(--radius)] outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
          onClick={() => setZoom(true)}
        >
          <img
            {...rest}
            src={url}
            alt={altText}
            draggable={false}
            loading="lazy"
            data-streamdown="image"
            data-testid="md-attachment-image"
            className={className ? `${imgClass} ${className}` : imgClass}
          />
        </button>
        {zoom ? (
          <ModalOverlay label="图片预览" testId="md-image-preview" onClose={() => setZoom(false)}>
            <img
              src={url}
              alt={altText}
              data-testid="md-image-preview-img"
              className="max-h-[85vh] max-w-[85vw] cursor-default rounded-[var(--radius)] object-contain shadow-[0_8px_40px_rgba(0,0,0,0.6)]"
              onClick={(e) => e.stopPropagation()}
            />
          </ModalOverlay>
        ) : null}
      </>
    );
  }
  const placeholderClass =
    'inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--card)] px-2.5 py-1 text-xs text-[var(--text)]';
  if (!valid || failed) {
    return (
      <span className={placeholderClass} data-testid="md-attachment-failed">
        🖼 {altText || '附件图片'}（预览不可用）
      </span>
    );
  }
  return (
    <span className={placeholderClass} data-testid="md-attachment-loading">
      🖼 {altText || '附件图片'} 加载中…
    </span>
  );
}

/* ══════════════ 标题 / 列表 / 其它 ══════════════ */

const HEADING_CLASS: Record<'h1' | 'h2' | 'h3' | 'h4' | 'h5' | 'h6', string> = {
  h1: 'mt-6 mb-4 text-[18px] font-semibold',
  h2: 'mt-6 mb-4 text-[16px] font-semibold',
  h3: 'mt-6 mb-4 text-sm font-semibold',
  h4: 'mt-6 mb-4 text-sm font-semibold',
  h5: 'mt-6 mb-4 text-sm font-medium',
  h6: 'mt-6 mb-4 text-sm font-normal',
};
function heading(tag: keyof typeof HEADING_CLASS) {
  const cls = HEADING_CLASS[tag];
  return function MdHeading(props: ComponentProps<'h1'> & ExtraProps) {
    return createElement(tag, {
      ...domProps(props),
      'data-streamdown': `heading-${tag}`,
      className: cls,
    });
  };
}

function MdParagraph(props: ComponentProps<'p'> & ExtraProps) {
  return <p {...(domProps(props) as ComponentProps<'p'>)} />;
}
function MdUl(props: ComponentProps<'ul'> & ExtraProps) {
  return (
    <ul
      {...(domProps(props) as ComponentProps<'ul'>)}
      data-streamdown="unordered-list"
      className="my-3 list-outside list-disc space-y-1.5 pl-5 marker:text-[var(--muted)] [&_ul]:my-1.5 [&_ol]:my-1.5"
    />
  );
}
function MdOl(props: ComponentProps<'ol'> & ExtraProps) {
  return (
    <ol
      {...(domProps(props) as ComponentProps<'ol'>)}
      data-streamdown="ordered-list"
      className="my-3 list-inside list-decimal space-y-1.5 pl-0 marker:text-[var(--muted)] [&_ul]:my-1.5 [&_ol]:my-1.5"
    />
  );
}
function MdLi(props: ComponentProps<'li'> & ExtraProps) {
  return (
    <li
      {...(domProps(props) as ComponentProps<'li'>)}
      data-streamdown="list-item"
      className="pl-1 [&>p]:my-0 [&>p]:inline"
    />
  );
}
function MdBlockquote(props: ComponentProps<'blockquote'> & ExtraProps) {
  return (
    <blockquote
      {...(domProps(props) as ComponentProps<'blockquote'>)}
      data-streamdown="blockquote"
      className="my-4 border-l-2 border-[var(--border)] pl-3 text-[var(--muted-light)] [&_p]:my-0 [&_p+p]:mt-2"
    />
  );
}
function MdHr(props: ComponentProps<'hr'> & ExtraProps) {
  return (
    <hr
      {...(domProps(props) as ComponentProps<'hr'>)}
      data-streamdown="horizontal-rule"
      className="my-6 border-[var(--border)]"
    />
  );
}

const MD_COMPONENTS: Components = {
  p: MdParagraph,
  h1: heading('h1'),
  h2: heading('h2'),
  h3: heading('h3'),
  h4: heading('h4'),
  h5: heading('h5'),
  h6: heading('h6'),
  ul: MdUl,
  ol: MdOl,
  li: MdLi,
  blockquote: MdBlockquote,
  hr: MdHr,
  a: MdLink,
  img: MdImage,
  strong: (props) => {
    const { className, ...rest } = domProps(props) as ComponentProps<'strong'>;
    return <strong {...rest} className={className ? `font-medium ${className}` : 'font-medium'} />;
  },
  table: MdTable,
  thead: (props) => <thead {...(domProps(props) as ComponentProps<'thead'>)} />,
  tbody: (props) => <tbody {...(domProps(props) as ComponentProps<'tbody'>)} />,
  tr: MdTr,
  th: MdTh,
  td: MdTd,
  code: (props) => {
    // 块级代码（pre 组件给 code 元素打 data-block 标记——Streamdown 约定）
    if ('data-block' in props) {
      const lang =
        /(?:^|\s)language-([^\s]+)/.exec(props.className ?? '')?.[1]?.toLowerCase() ?? '';
      // Mermaid 图源交还 Streamdown 默认组件（图表卡片 + 放大查看/缩放平移/全屏
      // 预览——参照 codeBlock.mermaid.* 面板能力）；其余语言走我们的代码块卡片
      // （换行/复制两钮，无下载/行号/限高）
      if (lang === 'mermaid') {
        return createElement(defaultComponents.code as ComponentType<typeof props>, props);
      }
      return <MdCodeBlock code={textOf(props.children)} language={lang} />;
    }
    return <MdInlineCode {...props} />;
  },
};

export function Markdown(props: {
  children: string;
  streaming?: boolean;
  className?: string;
  /** 紧凑行高 1.5（用户气泡：参照实现气泡是纯文本行，不吃 Markdown 根的
   *  1.75 行高——单行气泡 45px = 上下 12px + 21px） */
  dense?: boolean;
}) {
  const streaming = !!props.streaming;
  // 流式正文逐词浮现（参照实现 tW：streaming 时把 streamingRevealRehypePlugin
  // 追加到 rehype 链末尾；完成态不挂——整段静态呈现）。插件状态按实例隔离，
  // 每次渲染提交后 commit（结算排程 / 记已浮现快照）
  const [reveal] = useState(() => createStreamingReveal());
  const rehypePlugins = useMemo(
    () => (streaming ? [...MD_REHYPE_PLUGINS, reveal.plugin] : MD_REHYPE_PLUGINS),
    [streaming, reveal],
  );
  useEffect(() => {
    reveal.commit();
  });
  return (
    <Streamdown
      mode={streaming ? 'streaming' : 'static'}
      parseIncompleteMarkdown={streaming}
      animated={false}
      isAnimating={false}
      lineNumbers={false}
      codeBlockMaxHeight={0}
      tableMaxHeight={0}
      controls={{ table: { fullscreen: false }, mermaid: { download: false } }}
      shikiTheme={['github-light', 'github-dark']}
      components={MD_COMPONENTS}
      rehypePlugins={rehypePlugins}
      linkSafety={MD_LINK_SAFETY}
      plugins={MD_PLUGINS}
      translations={MD_TRANSLATIONS}
      className={`${props.dense ? 'text-sm leading-[1.5]' : 'text-sm leading-[1.75]'} tracking-wide${
        props.className ? ` ${props.className}` : ''
      }`}
    >
      {props.children}
    </Streamdown>
  );
}
