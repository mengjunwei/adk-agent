import { useCallback, useContext, useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import { copyText } from '@/utils/clipboard';
import { msg } from '@/feedback';
import { interactionTypeOf } from '@/utils/interaction';
import {
  SubagentNamesContext,
  agentColorOf,
  childStateText,
  responseNameOf,
  responseStatusOf,
  subagentDisplayName,
  subagentToolFamily,
  targetSubagentIdOf,
} from '@/utils/subagentRows';
import {
  classifyTool,
  diffCountsOf,
  diffRowsOf,
  fileContentOf,
  fileNameOf,
  filePathOf,
  isErrorResponse,
  needsCommandClamp,
  remainingArgsJson,
  screenshotImageOf,
  shellCommand,
  shellExitCode,
  toolBodyKind,
  toolImageOf,
  toolKindLabel,
  toolSummaryText,
  toolTitle,
  todoItemsOf,
} from '@/utils/toolDisplay';
import { useAttachmentBlob } from '@/utils/useAttachmentBlob';
import { ImageLightbox } from '@/components/ImageLightbox';
import { TodoCard } from '@/components/TodoCard';
import { ToolIcon, mcpSourceOf } from '@/utils/toolIcon';
import {
  Icon,
  ICON_CHECK,
  ICON_CHEVRON_DOWN,
  ICON_CHEVRON_RIGHT,
  ICON_COPY,
  ICON_FILE,
} from '@/components/icons';

/** 图标钮（参照实现 Button ghost + icon-md：size-7 / rounded-lg / 图标 14px）。 */
const ICON_BTN =
  'inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[8px] text-[var(--text)] transition-colors outline-none select-none hover:bg-[var(--hover)] focus-visible:ring-2 focus-visible:ring-[var(--accent)] [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*=size-])]:size-3.5';

/**
 * 复制钮（参照实现 XU 复制钮：幽灵图标钮，点后图标打勾 2s + sr-only 文案——
 * 屏幕阅读器可感知；copyText 含 http 非安全上下文降级，成败均给 toast 反馈）。
 */
function CopyButton(props: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const onCopy = async () => {
    const ok = await copyText(props.text);
    if (!ok) {
      msg.error('复制失败，请手动复制');
      return;
    }
    msg.success('已复制');
    setCopied(true);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setCopied(false), 2000);
  };
  return (
    <button
      type="button"
      aria-label={copied ? '已复制' : '复制'}
      title={copied ? '已复制' : '复制'}
      data-testid="copy-btn"
      data-copied={copied ? 'true' : undefined}
      onClick={onCopy}
      className={ICON_BTN}
    >
      <span className="sr-only">{copied ? '已复制' : '复制'}</span>
      <Icon className={copied ? 'text-[var(--done)]' : undefined}>
        {copied ? ICON_CHECK : ICON_COPY}
      </Icon>
    </button>
  );
}

/**
 * 工具卡展开态记忆（模块级 Set 按 item.id——P1 审计 #3）：消息列表虚拟化
 * （overscan 10）会把滚离渲染窗口的工具卡卸载、滚回时重挂为新实例——组件内
 * useState 归零，"展开→滚动→滚回"卡重新收起。item.id 会话内稳定（实时 nextId
 * / 回放 ordinal 键），模块级承载跨实例存活；会话切换由 ChatPage
 * resetToolExpandMemo 清空（askDrafts 同款收口——跨会话不残留旧展开态）。
 */
const expandedCards = new Set<string>();

/** 清空工具卡展开态记忆（ChatPage 会话切换/卸载 cleanup 调用；测试隔离同用）。
 * 折叠组侧记忆在 ToolCallGroup 的 resetToolGroupExpandMemo（同款机制组键不同）。 */
export function resetToolExpandMemo(): void {
  expandedCards.clear();
}

/** 展开体各形态专段已占用的参数键（其余键进「参数」段，不重复展示）。
 * file 的 old/new 由 diff 视图承载（args 构造兜底命中时同理）。 */
function shownKeysOf(kind: 'shell' | 'file' | 'params'): string[] {
  if (kind === 'shell') return ['command', 'cmd'];
  if (kind === 'file') return ['path', 'file_path', 'file', 'content', 'old', 'new'];
  return [];
}

type ScrollMask = 'none' | 'top' | 'bottom' | 'both';
const MASK_CLASS: Record<Exclude<ScrollMask, 'none'>, string> = {
  top: '[mask-image:linear-gradient(to_bottom,transparent_0,black_24px,black_100%)]',
  bottom:
    '[mask-image:linear-gradient(to_bottom,black_0,black_calc(100%_-_24px),transparent_100%)]',
  both: '[mask-image:linear-gradient(to_bottom,transparent_0,black_24px,black_calc(100%_-_24px),transparent_100%)]',
};

/**
 * 输出滚动盒（参照实现 ogn）：5 行高（5lh）的自跟随滚动盒——内容增长自动跟到
 * 底，用户上滚即停；仍可滚的方向挂 24px 渐隐遮罩（data-scroll-mask）。
 */
function OutputBox(props: { text: string; live: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  const [following, setFollowing] = useState(true);
  const [mask, setMask] = useState<ScrollMask>('none');
  const measure = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const max = el.scrollHeight - el.clientHeight;
    const top = el.scrollTop > 1;
    const bottom = el.scrollTop < max - 1;
    setMask(max <= 1 ? 'none' : top && bottom ? 'both' : top ? 'top' : bottom ? 'bottom' : 'none');
  }, []);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (following) el.scrollTop = el.scrollHeight;
    // 遮罩量测走 rAF（渲染提交后布局稳定再量——setState 不落 effect 同步路径）
    const raf = requestAnimationFrame(measure);
    return () => cancelAnimationFrame(raf);
  }, [props.text, following, measure]);
  const onScroll = () => {
    const el = ref.current;
    if (!el) return;
    setFollowing(el.scrollTop >= el.scrollHeight - el.clientHeight - 4);
    measure();
  };
  return (
    <div
      ref={ref}
      onScroll={onScroll}
      data-testid="bash-output-scroll"
      data-following={following ? 'true' : undefined}
      data-scroll-mask={mask}
      className={`min-h-0 w-full max-w-full max-h-[5lh] flex-none overflow-y-auto leading-5${
        mask === 'none' ? '' : ` ${MASK_CLASS[mask]}`
      }`}
    >
      <pre className="whitespace-pre-wrap break-words font-mono text-sm leading-5 text-[var(--muted-light)]">
        {props.text}
      </pre>
    </div>
  );
}

/** 详情段（参照实现 i0：小标签头 + 右侧复制钮 + 限高 240px 滚动体；相邻段上分隔线）。 */
function DetailSection(props: {
  label: string;
  text: string;
  testId?: string;
  sizeNote?: boolean;
}) {
  return (
    <section
      data-testid={props.testId}
      className="min-w-0 space-y-2 [&+section]:border-t [&+section]:border-[var(--border)] [&+section]:pt-3"
    >
      <header className="flex min-h-6 items-center justify-between gap-2 text-xs text-[var(--muted)]">
        <h4>{props.label}</h4>
        <CopyButton text={props.text} />
      </header>
      <div className="max-h-60 min-w-0 overflow-auto text-sm text-[var(--muted-light)]">
        <pre className="whitespace-pre-wrap [overflow-wrap:anywhere] font-mono">{props.text}</pre>
      </div>
      {props.sizeNote ? (
        // 字数提示行（审计 P3 #19 的可行子集——summary 是后端截断产物，前端无全文
        // 可展开，只标注可得内容总量）
        <div className="text-right text-[10px] text-[var(--muted)]" data-testid="tool-output-size">
          … 共 {props.text.length} 字
        </div>
      ) : null}
    </section>
  );
}

/**
 * vision 产物缩略图（item 282 A-3）：vision_crop / vision_redact /
 * vision_annotate 的响应 fileId 经共享字节通道 useAttachmentBlob 拉 blob →
 * 缩略图常显（折叠体外，与截图卡同位），点击开共享 ImageLightbox。加载中/
 * fetch 失败（403 属主墙 / 404 等）不渲染任何东西——工具卡回落纯文本不破版。
 */
function VisionThumb(props: { fileId: string; filename?: string }) {
  const { url } = useAttachmentBlob(props.fileId);
  const [zoomed, setZoomed] = useState(false);
  if (!url) return null;
  const alt = props.filename || '产物图片';
  return (
    <>
      <div className="pt-2" data-testid="tool-card-vision">
        <button
          type="button"
          aria-label={`放大预览 ${alt}`}
          className="block cursor-zoom-in border-0 bg-transparent p-0"
          onClick={() => setZoomed(true)}
        >
          <img
            src={url}
            alt={alt}
            className="max-h-[240px] max-w-full rounded-[var(--radius-sm)] border border-[var(--border)] object-contain"
            data-testid="tool-card-vision-image"
          />
        </button>
      </div>
      {zoomed ? (
        <ImageLightbox
          url={url}
          alt={alt}
          onClose={() => setZoomed(false)}
          testId="tool-card-vision-lightbox"
          downloadName={alt}
        />
      ) : null}
    </>
  );
}

/**
 * 工具行（对齐参照实现 wT/p2e 行式工具块——收起态是**一行式摘要**，无卡盒）：
 * `[图标] 动作标签  摘要文本（命令 / 文件名 / 查找 pattern）  状态文本  ›`
 * - 动作标签（kindLabel）：运行中渐变流动动词（正在执行 / 正在读取 …），完成态
 *   灰字动词（已执行 / 已读取 …）；
 * - 摘要文本：shell 取命令（等宽截断）、文件读写取文件名、搜索类「查找 {pattern}」、
 *   写入类带 +N / −N 增删计数；未识别工具回落标题；
 * - 状态文本：失败「执行失败」（红字 + 点线下划线，悬浮 title 看错误摘要——失败
 *   不被折叠吞掉）、审批等待「等待审批 / 等待用户回答」、中断「已停止」、回放孤儿
 *   「结果未记录」；成功静默无标记；
 * - chevron 悬停显形、展开态朝下并常显；默认收起（用户裁定"默认都关闭"，与参照
 *   实现默认 closed 一致），点行展开。
 * 展开体（content，`pt-2` 无缩进无边框）：
 * - shell：内嵌卡（参照 lgn）——`$ 命令` 块（3 行钳制，「展开命令」展开到 10 行内
 *   滚动）+ 输出自跟随滚动盒（5 行）+ 复制钮；
 * - 其余：详情卡（参照 d0 fallback-details）——路径 / 红绿 diff 预览 / 内容 / 参数 /
 *   结果各段（段头带复制钮）。
 * 响应结构化能力（response 数据面——回放 meta.response 原值，流式期缺席）：write/
 * edit_file unified diff 红绿视图（response.diff 优先、args 构造兜底仅成功态放行——
 * 命中时 content 块隐藏防同文两显；失败态不渲染 diff，错误详情走结果段）、screenshot
 * base64 图片常显。
 * inGroup：组内子卡隐藏前导图标与 MCP 来源徽标（参照实现组内
 * `[data-summary-leading-icon]:hidden`——组头图标已承载）；展开体保留。
 * preview：摘要组头的活动行镜像态（参照 pC 预览上下文）——只出摘要行，不可点、
 * 无 chevron 无展开体。
 * 子代理通信族行（message_subagent / subagent_status——参照会话族工具行）：动作
 * 标签后跟目标子智能体名（按名取子代理色），查状态行再带子代理状态文案。
 * 展开态经模块级 expandedCards 记忆（虚拟化卸载重挂不归零）。
 */
export function ToolCard(props: { item: ToolCallItem; inGroup?: boolean; preview?: boolean }) {
  const { item, inGroup } = props;
  const preview = !!props.preview;
  const subagentNames = useContext(SubagentNamesContext);
  const title = toolTitle(item.tool, item.args);
  const kind = toolBodyKind(item.tool);
  const running = item.status === 'running';
  // 在途（running / 审批等待 held）用进行时标签，终态用完成时标签
  const kindLabel = toolKindLabel(item.tool, running || item.status === 'held');
  // MCP 来源徽标：`mcp__{slug}__{tool}` 前缀解析 server slug（参照 sourceLabel 小徽标
  // 同位——动作标签后）；组内子卡随图标一并隐藏
  const mcpSource = inGroup ? null : mcpSourceOf(item.tool);
  const summary = toolSummaryText(item.tool, item.args);
  const cmd = kind === 'shell' ? shellCommand(item.args) : '';
  const path = kind === 'file' ? filePathOf(item.args) : '';
  // 文件写入类 diff 视图：response.diff（unified diff 原生字段）优先、args 构造
  // 兜底（命中时 content 块隐藏——同一写入不显示两遍）。兜底仅在成功态放行
  // （status ok/unknown 且响应非 error）：失败的工具调用 args 照常含写入字段，
  // 兜底会渲染红绿"伪成功 diff"（成功暗示）并把错误详情挤出展开体；
  // 失败态不渲染 diff，错误详情恢复走结果段
  const succeeded =
    (item.status === 'ok' || item.status === 'unknown') && !isErrorResponse(item.response);
  const diffRows = kind === 'file' && succeeded ? diffRowsOf(item.response, item.args) : null;
  const diffCount = diffCountsOf(diffRows);
  const content = kind === 'file' && !diffRows ? fileContentOf(item.args) : '';
  const paramsJson = kind === 'todos' ? '' : remainingArgsJson(item.args, shownKeysOf(kind));
  // shell exit 码（response.exitCode 原生字段；流式期无 response 缺席，回放路径恒
  // 可得）——参照实现摘要行不出退出码，收进展开体的输出段头
  const exitCode = kind === 'shell' ? shellExitCode(item.response) : null;
  // screenshot 截图（response {mimeType, base64} → data URL）
  const shotUrl = screenshotImageOf(item.response);
  // vision 编辑产物（response {fileId, filename, mime} → /api/files/{id} 通道；
  // 与 A-1 折叠豁免同源判定 toolImageOf）
  const toolImage = toolImageOf(item.tool, item.response);
  const visionImage = toolImage?.fileId ? toolImage : null;
  // 任务清单（ZCode 逆向规格）：write_todos/update_todo 的 {items,revision} 结果
  // → TodoCard 直出（替代参数/输出 JSON 直陈）；响应缺席回落 args.items（流式
  // running 期即显计划）
  const todos = kind === 'todos' ? todoItemsOf(item.response, item.args) : null;
  // 输出文本：summary=tool_call_finished 结果文本（两条数据面，均截断——前端有多少
  // 显示多少）：流式=后端 translate.rs summarize（响应 JSON 序列化前 200 字符）；
  // 回放=前端 deriveResultSummary（error 文本 160 / pretty JSON 300 截断）。
  // held 等待中间态不呈输出（等待回答语义，非结果）
  const output = kind === 'todos' ? '' : item.status === 'held' ? '' : item.summary;
  const clampCmd = needsCommandClamp(cmd);
  // diffRows 纳入展开理由（输出块在 diff 命中时跳过——展开体仍需可达）
  const canExpand = Boolean(cmd || path || content || paramsJson || output || diffRows);
  // 展开态经模块级 expandedCards 记忆（P1 审计 #3）：初始化读取 + toggle 写回，
  // 虚拟化卸载重挂不再归零
  const [open, setOpen] = useState(() => expandedCards.has(item.id));
  const [cmdFull, setCmdFull] = useState(false);
  const toggleOpen = () => {
    setOpen((v) => {
      if (v) expandedCards.delete(item.id);
      else expandedCards.add(item.id);
      return !v;
    });
  };
  // 状态文本（参照 statusNode）：失败 / 等待 / 中断 / 回放孤儿；成功静默
  const status =
    item.status === 'failed'
      ? { kind: 'failed', text: '执行失败', title: item.summary || undefined }
      : item.status === 'held'
        ? {
            kind: 'held',
            // held 文案分流：ask=等用户回答 / 其余审批类=等审批（与 InteractionCard
            // held 口径同源）
            text: interactionTypeOf(item.tool) === 'ask' ? '等待用户回答' : '等待审批',
            title: undefined,
          }
        : item.status === 'aborted'
          ? { kind: 'aborted', text: '已停止', title: undefined }
          : item.status === 'unknown' && !item.summary
            ? { kind: 'unknown', text: '结果未记录', title: undefined }
            : null;
  const failed = item.status === 'failed';
  // 已识别工具族无专有摘要时（实时流 started 事件不带 args）只留动作标签——
  // 「已执行 执行命令」式重复不出现；未识别工具（other 桶）回落标题
  // （派生标签「分类 · 细节」去掉与动作标签重复的分类前缀）
  const fallbackPrimary =
    !summary.text && classifyTool(item.tool) === 'other'
      ? title.startsWith(`${kindLabel} · `)
        ? title.slice(kindLabel.length + 3)
        : title
      : '';
  // 展开体是否走 shell 内嵌卡（命令块 + 输出滚动盒）
  const shellBody = kind === 'shell';
  // 子代理通信族行（发消息 / 查状态）：目标子智能体名 + 查状态行的子代理状态
  const session = subagentToolFamily(item.tool);
  const sessionTarget = session ? targetSubagentIdOf(item) : null;
  const sessionName = session
    ? (responseNameOf(item) ?? subagentDisplayName(sessionTarget, subagentNames))
    : '';
  const childState = session === 'status' ? childStateText(responseStatusOf(item)) : null;
  const childFailed = session === 'status' && responseStatusOf(item) === 'failed';

  return (
    <div
      className={`flex min-w-0 flex-col${preview ? '' : ' w-full'}`}
      data-testid="tool-card"
      data-status={item.status}
      data-state={open && canExpand ? 'open' : 'closed'}
      data-tool-name={item.tool}
      data-preview={preview ? 'true' : undefined}
    >
      <div
        role={preview ? undefined : 'button'}
        tabIndex={preview ? undefined : 0}
        aria-expanded={!preview && canExpand ? open : undefined}
        title={preview ? undefined : summary.text || title}
        data-testid="tool-card-head"
        onClick={!preview && canExpand ? toggleOpen : undefined}
        onKeyDown={
          !preview && canExpand
            ? (e) => {
                if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                  e.preventDefault();
                  toggleOpen();
                }
              }
            : undefined
        }
        className={`group/tool-summary summary-hover-text inline-flex max-w-full items-center gap-2 self-start text-left text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
          preview ? 'pointer-events-none' : canExpand ? 'cursor-pointer' : 'cursor-default'
        }`}
      >
        {!inGroup ? (
          <span
            data-summary-leading-icon=""
            className="shrink-0 text-[var(--muted)] transition-colors group-hover/tool-summary:text-[var(--text)]"
          >
            <ToolIcon tool={item.tool} size={16} />
          </span>
        ) : null}
        <span
          data-testid="tool-kind-label"
          className={`shrink-0 whitespace-nowrap font-normal ${
            running ? 'gradient-text' : 'text-[var(--muted)]'
          }`}
        >
          {kindLabel}
        </span>
        {mcpSource ? (
          <span
            className="tool-source shrink-0 rounded border border-[var(--border)] bg-[var(--hover)] px-1.5 py-0.5 text-[10px] leading-none text-[var(--muted)]"
            data-testid="tool-source"
            title={`MCP · ${mcpSource}`}
          >
            {mcpSource}
          </span>
        ) : null}
        {/* 子代理通信族：目标子智能体名（按名取子代理色——参照会话族行的目标
            名片位）+ 查状态行的子代理状态文案 */}
        {session ? (
          <span
            data-testid="tool-subagent-target"
            data-summary-preserve-color=""
            title={`目标子智能体 ${sessionName}`}
            className="inline-flex min-w-0 max-w-36 shrink-0 items-center truncate font-normal leading-[1.5]"
            style={{ color: agentColorOf(sessionName) }}
          >
            {sessionName}
          </span>
        ) : null}
        {childState ? (
          <span
            data-testid="tool-child-state"
            className={`shrink-0 whitespace-nowrap ${
              childFailed ? 'text-[var(--error)]' : 'text-[var(--muted)]'
            }`}
          >
            {childState}
          </span>
        ) : null}
        <div className="flex min-w-0 max-w-full items-center gap-2 font-normal text-[var(--muted-light)]">
          {summary.kind === 'command' ? (
            <code className="min-w-0 truncate font-mono" data-testid="tool-command">
              {summary.text}
            </code>
          ) : null}
          {summary.kind === 'path' ? (
            <span
              className="inline-flex min-w-0 max-w-full items-center gap-1.5 text-[var(--text)]"
              title={summary.text}
              data-testid="tool-file-name"
            >
              <Icon size={16} className="shrink-0 text-[var(--muted)]">
                {ICON_FILE}
              </Icon>
              <span className="min-w-0 shrink truncate">{fileNameOf(summary.text)}</span>
            </span>
          ) : null}
          {summary.kind === 'query' ? (
            <span className="min-w-0 truncate" data-testid="tool-query">
              {summary.text}
            </span>
          ) : null}
          {fallbackPrimary && fallbackPrimary !== kindLabel ? (
            <span className="min-w-0 truncate text-[var(--text)]" data-testid="tool-primary">
              {fallbackPrimary}
            </span>
          ) : null}
          {diffCount ? (
            <span
              className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap font-mono leading-none tabular-nums text-xs"
              data-testid="tool-diff-count"
            >
              {diffCount.add ? <span className="text-[var(--done)]">+{diffCount.add}</span> : null}
              {diffCount.del ? <span className="text-[var(--error)]">−{diffCount.del}</span> : null}
            </span>
          ) : null}
          {status ? (
            <span
              data-testid="tool-status-label"
              data-status-kind={status.kind}
              data-summary-preserve-color=""
              title={status.title}
              className={`whitespace-nowrap ${
                status.kind === 'failed'
                  ? 'cursor-help text-[var(--error)] underline decoration-dotted underline-offset-2'
                  : 'text-[var(--muted)]'
              }`}
            >
              {status.text}
            </span>
          ) : null}
        </div>
        {/* 展开箭头（参照 data-summary-chevron：悬停显形、展开态朝下并常显）；
            无可展开内容 / 预览镜像态不渲染（安静一行） */}
        {canExpand && !preview ? (
          <Icon
            testId="tool-card-chevron"
            className={`size-4 shrink-0 text-[var(--muted)] opacity-0 transition-transform transition-opacity duration-200 ease-out will-change-transform group-hover/tool-summary:opacity-100 focus-visible:opacity-100${
              open ? ' rotate-90 opacity-100' : ' rotate-0'
            }`}
          >
            {ICON_CHEVRON_RIGHT}
          </Icon>
        ) : null}
      </div>
      {/* 任务清单恒显（ZCode 清单面语义——不折叠进展开体） */}
      {kind === 'todos' && todos && !preview ? (
        <div className="pt-2" data-testid="tool-card-todos">
          <TodoCard items={todos} />
        </div>
      ) : null}
      {open && canExpand && !preview ? (
        <div className="pt-2" data-testid="tool-card-body">
          {shellBody ? (
            // shell 内嵌卡（参照 lgn execute-detail：命令块 + 输出滚动盒）
            <div
              className="mb-2 space-y-3 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-4 py-3"
              data-testid="tool-card-shell"
            >
              {cmd ? (
                <div className="space-y-1" data-testid="tool-card-cmd">
                  <div className="flex items-start gap-2 font-sans text-sm text-[var(--text)]">
                    <div className="grid min-w-0 flex-1 grid-cols-[1ch_minmax(0,1fr)] gap-x-2 gap-y-1 font-mono">
                      <div
                        data-testid="execute-command"
                        tabIndex={cmdFull ? 0 : undefined}
                        className={`col-span-2 -mr-3 min-w-0 pr-3 leading-5 ${
                          cmdFull ? 'max-h-[10lh] overflow-y-auto' : 'max-h-[3lh] overflow-hidden'
                        }`}
                      >
                        <div className="flex items-start gap-2">
                          <span
                            data-testid="execute-command-prompt"
                            className="shrink-0 text-[var(--muted)]"
                          >
                            $
                          </span>
                          <pre className="min-w-0 flex-1 whitespace-pre-wrap break-words font-mono">
                            {cmd}
                          </pre>
                        </div>
                      </div>
                      {clampCmd || cmdFull ? (
                        <button
                          type="button"
                          data-command-preview-toggle=""
                          aria-expanded={cmdFull}
                          data-testid="tool-card-cmd-toggle"
                          onClick={() => setCmdFull((v) => !v)}
                          className="col-start-2 justify-self-start cursor-pointer border-0 bg-transparent px-0 text-xs font-normal text-[var(--muted)] focus-visible:underline focus-visible:outline-none hover:text-[var(--text)]"
                        >
                          {cmdFull ? '收起' : '展开命令'}
                          <Icon className={`inline-block size-3 ${cmdFull ? 'rotate-180' : ''}`}>
                            {ICON_CHEVRON_DOWN}
                          </Icon>
                        </button>
                      ) : null}
                    </div>
                    <CopyButton text={cmd} />
                  </div>
                </div>
              ) : null}
              {output ? (
                <div className="relative" data-testid="tool-card-output">
                  {/* 输出段头：可得时带退出码（参照实现摘要行不出退出码，收进这里） */}
                  <div className="mb-1 flex min-h-6 items-center justify-between gap-2 text-xs text-[var(--muted)]">
                    <h4 data-testid="tool-output-label">
                      输出{exitCode !== null ? ` · exit ${exitCode}` : ''}
                    </h4>
                    <CopyButton text={output} />
                  </div>
                  <OutputBox text={output} live={running} />
                  <div
                    className="mt-1 text-right text-[10px] text-[var(--muted)]"
                    data-testid="tool-output-size"
                  >
                    … 共 {output.length} 字
                  </div>
                </div>
              ) : !running && item.status !== 'held' ? (
                // 参照实现：完成且无输出 →「没有输出。」
                <p
                  className="font-mono text-sm text-[var(--muted)]"
                  data-testid="tool-card-no-output"
                >
                  没有输出。
                </p>
              ) : null}
            </div>
          ) : (
            // 其余工具详情卡（参照 d0 fallback-details）
            <div
              className="min-w-0 space-y-3 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--tool-inset-bg)] p-3"
              data-testid="tool-card-detail"
            >
              {path ? <DetailSection label="路径" text={path} testId="tool-card-path" /> : null}
              {/* 文件写入 diff 预览（红绿行 + gutter 着色，240px 钳制内滚动；
                  response.diff unified 解析 / args 构造兜底） */}
              {diffRows ? (
                <div
                  className="diff-section mb-2 max-h-60 overflow-auto rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)]"
                  data-testid="tool-card-diff"
                >
                  {diffRows.map((r, i) => (
                    <div key={i} className={`diff-line ${r.type}`}>
                      <span className="diff-gutter">
                        {r.type === 'add' ? '+' : r.type === 'del' ? '−' : ''}
                      </span>
                      <span className="diff-text">{r.text}</span>
                    </div>
                  ))}
                </div>
              ) : null}
              {content ? (
                <DetailSection label="内容" text={content} testId="tool-card-content" />
              ) : null}
              {paramsJson ? (
                <DetailSection label="参数" text={paramsJson} testId="tool-card-params" />
              ) : null}
              {/* 结果段：diff 视图已渲染的写入类工具跳过结果 JSON（防同文两显——
                  diff 已是 response.diff 的结构化呈现）；失败态（无 diff）恒走这里
                  展示错误详情 */}
              {output && (!diffRows || !succeeded) ? (
                <DetailSection
                  label={failed ? '错误' : '结果'}
                  text={output}
                  testId="tool-card-output"
                  sizeNote
                />
              ) : null}
            </div>
          )}
        </div>
      ) : null}
      {/* 截图结果卡（screenshot 工具 response {mimeType, base64} → data URL 常显——
          结果即图片，折叠无意义，不进展开体） */}
      {shotUrl && !preview ? (
        <div className="pt-2" data-testid="tool-card-shot">
          <img src={shotUrl} alt="截图" className="shot-img" />
        </div>
      ) : null}
      {/* vision 产物缩略图（item 282 A-3：fileId 经共享字节通道拉 blob 常显——
          折叠体外，点击开 ImageLightbox；失败静默不破版） */}
      {visionImage?.fileId && !preview ? (
        <VisionThumb
          // fileId 变化时重挂（hook 按新 fileId 重新拉取）
          key={visionImage.fileId}
          fileId={visionImage.fileId}
          filename={visionImage.filename}
        />
      ) : null}
    </div>
  );
}
