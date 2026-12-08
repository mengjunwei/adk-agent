import { useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import { interactionTypeOf } from '@/utils/interaction';
import {
  diffRowsOf,
  fileContentOf,
  filePathOf,
  isErrorResponse,
  needsCommandClamp,
  remainingArgsJson,
  runningLabel,
  screenshotImageOf,
  shellCommand,
  shellExitCode,
  toolBodyKind,
  toolTitle,
} from '@/utils/toolDisplay';
import { ToolIcon, mcpSourceOf } from '@/utils/toolIcon';

/**
 * 复制按钮：navigator.clipboard.writeText + 「已复制」反馈 1s（低调文本钮，
 * hover 提亮；剪贴板不可用时静默失败不炸 UI）。
 */
function CopyButton(props: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const onCopy = async () => {
    try {
      await navigator.clipboard.writeText(props.text);
      setCopied(true);
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), 1000);
    } catch {
      /* 剪贴板权限不可用：静默（按钮文案不变） */
    }
  };
  return (
    <button
      type="button"
      className="shrink-0 cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] bg-transparent px-2.5 py-[2px] text-[11px] font-medium text-[var(--muted)] opacity-0 transition-all duration-150 hover:border-[var(--accent)] hover:bg-[var(--accent-dim)] hover:text-[var(--accent)] focus-visible:opacity-100 group-hover/ta:opacity-100"
      data-testid="copy-btn"
      onClick={onCopy}
    >
      {copied ? '已复制' : '复制'}
    </button>
  );
}

/** 卡体段标签（参数/输出——section-label 同语义：10px 粗体大写字距微标签）。 */
function SectionLabel(props: { text: string }) {
  return (
    <div className="mb-1.5 text-[10px] font-bold tracking-[0.8px] text-[var(--muted)] uppercase">
      {props.text}
    </div>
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

/** 输出块复制钮容器（absolute right/top 8px、z-index 1）。 */
function OutputCopySlot(props: { text: string }) {
  return (
    <div className="absolute right-2 top-2 z-[1]">
      <CopyButton text={props.text} />
    </div>
  );
}

/** 展开体各形态专段已占用的参数键（其余键进「参数」段，不重复展示）。
 * file 的 old/new 由 diff 视图承载（args 构造兜底命中时同理）。 */
function shownKeysOf(kind: 'shell' | 'file' | 'params'): string[] {
  if (kind === 'shell') return ['command', 'cmd'];
  if (kind === 'file') return ['path', 'file_path', 'file', 'content', 'old', 'new'];
  return [];
}

/**
 * 工具卡（语义化 + 可展开卡体）：
 * 主行 = 工具图标（accent 淡底圆角方块）+ 语义标题（shell 显示命令、文件类显示
 * 路径，700 字重截断、title 悬浮看全文）+ 右侧状态标记 + chevron；点击主行展开
 * 卡体——shell 命令块（$ 前缀 + 钳制 + 展开全部）、文件路径/内容块、其余工具
 * 参数段、输出块与复制按钮（tool-code 等宽块）。
 * 输出默认收起（用户裁定"默认都关闭"——收起态=纯标题行，对齐参照实现收起形态；
 * 失败红块例外：错误摘要收起态保留独立可达性）。展开态输出块 = 等宽 pre 5 行钳制
 * 内部滚动（max-height calc(8.5em + 24px)——8.5em=5 行×1.7 行高，+24px 补
 * tool-code 垂直 padding，border-box 下 max-height 含 padding）+ 右上角复制钮
 * （同位：absolute right/top 8px、hover 显现）。
 * 卡面形态：令牌底色 + 发丝边 + radius 圆角 + 阴影/车削高光；失败/运行中给
 * 3px 状态色左边框（成功不上色——成功静默）。
 * 状态承载：running 渐变动词（无 spinner pill）/ ok 静默 ✓（shell 带 exit 码时
 * 「✓ exit N」安静行内）/ failed 红 pill（shell 带 exit 码时「exit N」红徽标）/
 * unknown 中性灰（回放孤儿：结果未记录，恒已结束）。
 * 响应结构化能力（response 数据面——回放 meta.response 原值，流式期缺席）：
 * shell exit 码徽标、write/edit_file unified diff 红绿视图（response.diff 优先、
 * args 构造兜底仅成功态放行——命中时 content 块隐藏防同文两显；失败态不渲染
 * diff（红绿=成功暗示），错误详情走输出块）、screenshot base64 图片常显。
 * inGroup：组内子卡隐藏前导图标与状态标记（组头 pill/对勾已承载，逐卡重复是噪音）；
 * 展开体保留（组内单卡展开看命令/输出）。
 */
export function ToolCard(props: { item: ToolCallItem; inGroup?: boolean }) {
  const { item, inGroup } = props;
  const title = toolTitle(item.tool, item.args);
  const kind = toolBodyKind(item.tool);
  // MCP 来源徽标（审计 P3 #20）：`mcp__{slug}__{tool}` 前缀解析 server slug——
  // 参照 serverName 小徽标同位（标题后、状态标记前）；组内子卡随图标一并隐藏
  const mcpSource = inGroup ? null : mcpSourceOf(item.tool);
  const cmd = kind === 'shell' ? shellCommand(item.args) : '';
  const path = kind === 'file' ? filePathOf(item.args) : '';
  // 文件写入类 diff 视图：response.diff（unified diff 原生字段）优先、args 构造
  // 兜底（命中时 content 块隐藏——同一写入不显示两遍）。兜底仅在成功态放行
  // （status ok/unknown 且响应非 error）：失败的工具调用 args 照常含写入字段，
  // 兜底会渲染红绿"伪成功 diff"（成功暗示）并把错误详情输出块挤出展开体；
  // 失败态不渲染 diff，错误详情恢复走输出块
  const succeeded =
    (item.status === 'ok' || item.status === 'unknown') && !isErrorResponse(item.response);
  const diffRows =
    kind === 'file' && succeeded ? diffRowsOf(item.response, item.args) : null;
  const content = kind === 'file' && !diffRows ? fileContentOf(item.args) : '';
  const paramsJson = remainingArgsJson(item.args, shownKeysOf(kind));
  // shell exit 码（response.exitCode 原生字段；
  // 流式期无 response 缺席，回放路径恒可得）
  const exitCode = kind === 'shell' ? shellExitCode(item.response) : null;
  // screenshot 截图（response {mimeType, base64} → data URL）
  const shotUrl = screenshotImageOf(item.response);
  // 输出块：summary=tool_call_finished 结果文本（两条数据面，均截断——前端有多少
  // 显示多少）：流式=后端 translate.rs summarize（响应 JSON 序列化前 200 字符）；
  // 回放=前端 deriveResultSummary（error 文本 160 / pretty JSON 300 截断）。
  // held 等待中间态不呈输出（等待回答语义，非结果）
  const output = item.status === 'held' ? '' : item.summary;
  const clampCmd = needsCommandClamp(cmd);
  // diffRows 纳入展开理由（输出块在 diff 命中时跳过——展开体仍需可达）
  const canExpand = Boolean(cmd || path || content || paramsJson || output || diffRows);
  // 输出默认收起（用户裁定"默认都关闭"对齐参照实现收起形态）：收起态=纯标题行
  //（失败红块除外——错误摘要独立可达性）；点开卡头才见输出/参数全文。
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

  return (
    <div
      className={`group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)] transition-[border-color,box-shadow] duration-200 ${
        item.status === 'failed'
          ? // 失败红边分支同样补 hover 提边（审计 P3：参照全状态卡 hover 均有
            // border-hover + 阴影加深——此前仅 running/其余分支有，failed 拖后腿）
            'border-[var(--border)] border-l-[3px] border-l-[var(--error)] hover:border-[var(--border-hover)]'
          : item.status === 'running'
            ? 'border-[var(--border)] border-l-[3px] border-l-[var(--doing)] hover:border-[var(--border-hover)]'
            : 'border-[var(--border)] hover:border-[var(--border-hover)]'
      }`}
      data-testid="tool-card"
      data-status={item.status}
    >
      <button
        type="button"
        className="flex w-full cursor-pointer items-center gap-2.5 rounded px-3.5 py-2 text-left text-xs transition-colors hover:bg-[var(--tool-head-hover)]"
        aria-expanded={canExpand ? open : undefined}
        data-testid="tool-card-head"
        onClick={() => canExpand && toggleOpen()}
      >
        {!inGroup ? (
          <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
            <ToolIcon tool={item.tool} />
          </span>
        ) : null}
        <span
          className={`min-w-0 truncate font-bold ${
            item.status === 'failed' ? 'text-[var(--error)]' : 'text-[var(--text-h)]'
          }`}
          title={title}
        >
          {item.status === 'running' ? (
            <span className="gradient-text">{runningLabel(item.tool)}</span>
          ) : (
            title
          )}
        </span>
        {/* MCP 来源徽标（参照 tool-source 小字胶囊：accent-dim 底 + muted 字） */}
        {mcpSource ? (
          <span className="tool-source shrink-0" data-testid="tool-source" title={`MCP · ${mcpSource}`}>
            {mcpSource}
          </span>
        ) : null}
        {!inGroup && item.status === 'ok' && exitCode !== null ? (
          // shell 成功：安静行内 exit 码（✓ 风格不做药丸）
          <span className="exit-quiet ml-auto shrink-0">✓ exit {exitCode}</span>
        ) : null}
        {!inGroup && item.status === 'ok' && exitCode === null ? (
          <span className="ml-auto shrink-0 text-xs font-bold leading-none text-[var(--done)]">✓</span>
        ) : null}
        {!inGroup && item.status === 'held' ? (
          <span className="ml-auto inline-flex shrink-0 items-center rounded-full border border-[var(--border)] bg-[var(--tool-inset-bg)] px-2.5 py-px text-[11px] font-bold leading-none text-[var(--muted)]">
            {/* held 文案分流：ask=等用户回答 / 其余审批类=等审批（ask 专用措辞
                不再套 shell 场景——与 InteractionCard held 口径同源） */}
            {interactionTypeOf(item.tool) === 'ask' ? '等待用户回答' : '等待审批'}
          </span>
        ) : null}
        {!inGroup && item.status === 'aborted' ? (
          // 真实中断终态（审计 P2）：中性灰「已中止」pill（参照 abort-pill 形态——
          // Square 方块图标；用户打断后卡面不再误标"等待审批"）
          <span
            className="ml-auto inline-flex shrink-0 items-center gap-1 rounded-full border border-[var(--border)] bg-[var(--tool-inset-bg)] px-2.5 py-px text-[11px] font-bold leading-none text-[var(--muted)]"
            data-testid="tool-abort-pill"
          >
            <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <rect x="5" y="5" width="14" height="14" rx="2" />
            </svg>
            已中止
          </span>
        ) : null}
        {!inGroup && item.status === 'failed' && exitCode !== null ? (
          // shell 失败：exit 码红徽标（exit N 语义强于笼统「失败」）
          <span className="exit-badge exit fail ml-auto shrink-0">exit {exitCode}</span>
        ) : null}
        {!inGroup && item.status === 'failed' && exitCode === null ? (
          <span className="ml-auto inline-flex shrink-0 items-center rounded-full border border-[rgba(239,68,68,0.3)] bg-[rgba(239,68,68,0.14)] px-2.5 py-px text-[11px] font-bold leading-none text-[var(--error)]">
            失败
          </span>
        ) : null}
        {/* 展开箭头（▸ 旋转 0.2s）；无可展开内容不渲染（安静一行）。
            右缘推挤：有状态标记（✓/pill）时由标记 ml-auto 负责，否则箭头自己 ml-auto
           （unknown 的「结果未记录」在卡底，不占主行） */}
        {canExpand ? (
          <span
            className={`shrink-0 text-[10px] text-[var(--muted)] transition-transform duration-200 ${
              open ? 'rotate-90' : ''
            } ${!inGroup && (item.status === 'ok' || item.status === 'failed') ? '' : 'ml-auto'}`}
            data-testid="tool-card-chevron"
          >
            ▸
          </span>
        ) : null}
      </button>
      {open && canExpand ? (
        <div
          className="space-y-2.5 border-t border-[var(--border)] px-3.5 pb-3 pt-1"
          data-testid="tool-card-body"
        >
          {/* shell 命令块：$ 提示符 + 等宽命令（钳制 + 展开全部）+ 复制 */}
          {cmd ? (
            <div className="-mx-3.5 border-b border-[var(--border)] bg-[var(--tool-inset-bg)] px-3.5 py-2" data-testid="tool-card-cmd">
              <div className="flex items-start gap-2">
                <span className="shrink-0 select-none font-mono text-xs font-bold leading-relaxed text-[var(--done)]">
                  $
                </span>
                <code
                  className={`min-w-0 flex-1 break-all font-mono text-xs leading-relaxed whitespace-pre-wrap text-[var(--text)] ${
                    !cmdFull && clampCmd ? 'line-clamp-3' : ''
                  }`}
                >
                  {cmd}
                </code>
                <CopyButton text={cmd} />
              </div>
              {clampCmd ? (
                <button
                  type="button"
                  className="mt-0.5 cursor-pointer text-[11px] text-[var(--muted)] transition-colors hover:text-[var(--accent)]"
                  data-testid="tool-card-cmd-toggle"
                  onClick={() => setCmdFull((v) => !v)}
                >
                  {cmdFull ? '收起' : '展开命令'}
                </button>
              ) : null}
            </div>
          ) : null}
          {/* 文件类：路径行（等宽截断 + 复制） */}
          {path ? (
            <div className="flex items-center gap-1.5" data-testid="tool-card-path">
              <span className="shrink-0 text-[10px] font-bold tracking-[0.8px] text-[var(--muted)] uppercase">
                路径
              </span>
              <span className="min-w-0 flex-1 truncate font-mono text-xs text-[var(--text-h)]" title={path}>
                {path}
              </span>
              <CopyButton text={path} />
            </div>
          ) : null}
          {/* 文件写入 diff 视图（红绿行 + 26px gutter 着色，
              320px 钳制内滚动；response.diff unified 解析 / args 构造兜底） */}
          {diffRows ? (
            <div className="diff-section" data-testid="tool-card-diff">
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
          {/* 文件内容块（write_file args.content——只读 tool-code + 复制） */}
          {content ? (
            <div data-testid="tool-card-content">
              <SectionLabel text="内容" />
              <pre className="tool-code max-h-[320px] overflow-y-auto">{content}</pre>
              <div className="mt-1 text-right">
                <CopyButton text={content} />
              </div>
            </div>
          ) : null}
          {/* 其余参数段（剔除专段键后 JSON null,2 格式化 + 复制） */}
          {paramsJson ? (
            <div data-testid="tool-card-params">
              <SectionLabel text="参数" />
              <pre className="tool-code max-h-[320px] overflow-y-auto">{paramsJson}</pre>
              <div className="mt-1 text-right">
                <CopyButton text={paramsJson} />
              </div>
            </div>
          ) : null}
          {/* 输出块（默认收起——用户裁定变更，见上方 open 注释）：
              等宽 pre 5 行钳制内部滚动（max-h calc(8.5em+24px) 覆盖 tool-code 的
              border/radius），复制钮 absolute 右上（shell-copy 同位 8px/z-1）。
              diff 视图已渲染的写入类工具跳过结果 JSON（防同文两显——diff 已是
              response.diff 的结构化呈现，转义串再显一次纯噪音）；失败态
              （无 diff——args 兜底不生效）恒走这里展示错误详情 */}
          {output && (!diffRows || !succeeded) ? (
            <div className="relative" data-testid="tool-card-output">
              <SectionLabel text="输出" />
              <pre className="tool-code max-h-[calc(8.5em+24px)] overflow-auto rounded-none border-none">
                {output}
              </pre>
              {/* 字数提示行（审计 P3 #19：参照「… +N 行 · 共 X KB」more-btn 的可行
                  子集——summary 是后端截断产物（流式 200 字符/回放 300 字符），
                  前端无全文本可展开，只标注可得内容总量；全文展开需后端 finished
                  事件带全量/回放 response 面支撑，登记限制） */}
              <div
                className="mt-1 text-right text-[10px] text-[var(--muted)]"
                data-testid="tool-output-size"
              >
                … 共 {output.length} 字
              </div>
              <OutputCopySlot text={output} />
            </div>
          ) : null}
        </div>
      ) : null}
      {/* 截图结果卡（screenshot 工具 response {mimeType, base64} → data URL 常显——
          结果即图片，折叠无意义，不进展开体） */}
      {shotUrl ? (
        <div className="mx-3.5 mb-2" data-testid="tool-card-shot">
          <img src={shotUrl} alt="截图" className="shot-img" />
        </div>
      ) : null}
      {/* shell 运行中提示行（审计 P2：参照 tool-running 横条形态——琥珀淡底 +
          spinner +「正在沙箱中执行…」）：默认收起裁定下运行反馈原只剩标题渐变
          动词，展开体近似空壳；提示行卡底常显补强运行中感知。仅 shell 特化
          （标题渐变动词已承载其余工具的运行反馈） */}
      {item.status === 'running' && kind === 'shell' ? (
        <div
          className="mx-3.5 mb-2 flex items-center gap-2 rounded-[var(--radius-sm)] border border-[var(--doing-dim)] bg-[var(--doing-dim)] px-2.5 py-1.5 text-xs font-semibold text-[var(--doing)]"
          data-testid="tool-card-running"
        >
          <span className="spinner small shrink-0 border-[var(--doing-dim)] border-t-[var(--doing)]" aria-hidden="true" />
          正在沙箱中执行…
        </div>
      ) : null}
      {/* 失败红块：收起态高调错误摘要（展开态隐藏——输出块已同文呈现，防两显）+
          hover 复制入口（收起态输出可达性——错误详情常需复制检索）。
          pr-16 给右上 hover 复制钮留常驻位——文本不再钻到钮下叠字（预览行同款） */}
      {item.status === 'failed' && item.summary && !open ? (
        <div
          className="relative mx-3.5 mb-2 line-clamp-2 whitespace-pre-wrap break-words rounded-[var(--radius-sm)] bg-[var(--error-dim)] py-1 pl-2 pr-16 text-xs text-[var(--error)]"
          title={item.summary}
        >
          {item.summary}
          <OutputCopySlot text={item.summary} />
        </div>
      ) : null}
      {/* 真实输出预览（ok/unknown 中性 inset 底——收起态即可见，直击"展开后空卡"痛点；
          展开态隐藏防与卡体「输出」段同文两显；failed 走上方红块）+ hover 复制入口
          （收起态输出可达性——结果区 label 行同位复制钮）；unknown 且无输出
          才「未记录」 */}
      {!open && item.status === 'unknown' && !item.summary ? (
        // --muted-light：回放孤儿提示是弱文字里需可读的一档（对齐 SubagentCard 等同类用法）
        <div className="mx-3.5 mb-2 text-[11px] text-[var(--muted-light)]">结果未记录</div>
      ) : null}
    </div>
  );
}
