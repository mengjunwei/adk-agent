import { useEffect, useRef, useState } from 'react';
import type { ToolCallItem } from '@/state/chat';
import {
  fileContentOf,
  filePathOf,
  needsCommandClamp,
  remainingArgsJson,
  runningLabel,
  shellCommand,
  toolBodyKind,
  toolTitle,
} from '@/utils/toolDisplay';
import { ToolIcon } from '@/utils/toolIcon';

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

/** 展开体各形态专段已占用的参数键（其余键进「参数」段，不重复展示）。 */
function shownKeysOf(kind: 'shell' | 'file' | 'params'): string[] {
  if (kind === 'shell') return ['command', 'cmd'];
  if (kind === 'file') return ['path', 'file_path', 'file', 'content'];
  return [];
}

/**
 * 工具卡（语义化 + 可展开卡体）：
 * 主行 = 工具图标（accent 淡底圆角方块）+ 语义标题（shell 显示命令、文件类显示
 * 路径，700 字重截断、title 悬浮看全文）+ 右侧状态标记 + chevron；点击主行展开
 * 卡体——shell 命令块（$ 前缀 + 钳制 + 展开全部）、文件路径/内容块、其余工具
 * 参数段、输出块与复制按钮（tool-code 等宽块）。
 * 卡面形态：令牌底色 + 发丝边 + radius 圆角 + 阴影/车削高光；失败/运行中给
 * 3px 状态色左边框（成功不上色——成功静默）。
 * 状态承载：running 渐变动词（无 spinner pill）/ ok 静默 ✓ / failed 红 pill /
 * unknown 中性灰（回放孤儿：结果未记录，恒已结束）。
 * inGroup：组内子卡隐藏前导图标与状态标记（组头 pill/对勾已承载，逐卡重复是噪音）；
 * 展开体保留（组内单卡展开看命令/输出）。
 */
export function ToolCard(props: { item: ToolCallItem; inGroup?: boolean }) {
  const { item, inGroup } = props;
  const title = toolTitle(item.tool, item.args);
  const kind = toolBodyKind(item.tool);
  const cmd = kind === 'shell' ? shellCommand(item.args) : '';
  const path = kind === 'file' ? filePathOf(item.args) : '';
  const content = kind === 'file' ? fileContentOf(item.args) : '';
  const paramsJson = remainingArgsJson(item.args, shownKeysOf(kind));
  // 输出块：流式 tool_call_finished 的 summary=结果文本（回放成功 summary 恒空——
  // 成功静默是回放层裁决，输出仅流式本次会话可见，数据面限制见任务报告）
  const output = item.status === 'ok' ? item.summary : '';
  const clampCmd = needsCommandClamp(cmd);
  const canExpand = Boolean(cmd || path || content || paramsJson || output);
  const [open, setOpen] = useState(false);
  const [cmdFull, setCmdFull] = useState(false);

  return (
    <div
      className={`group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)] transition-[border-color,box-shadow] duration-200 ${
        item.status === 'failed'
          ? 'border-[var(--border)] border-l-[3px] border-l-[var(--error)]'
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
        onClick={() => canExpand && setOpen((v) => !v)}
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
        {!inGroup && item.status === 'ok' ? (
          <span className="ml-auto shrink-0 text-xs font-bold leading-none text-[var(--done)]">✓</span>
        ) : null}
        {!inGroup && item.status === 'held' ? (
          <span className="ml-auto inline-flex shrink-0 items-center rounded-full border border-[var(--border)] bg-[var(--tool-inset-bg)] px-2.5 py-px text-[11px] font-bold leading-none text-[var(--muted)]">
            等待用户回答
          </span>
        ) : null}
        {!inGroup && item.status === 'failed' ? (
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
          {/* 输出块（流式完成 summary——shell 输出/read 文本等，滚动 + 复制） */}
          {output ? (
            <div data-testid="tool-card-output">
              <SectionLabel text="输出" />
              <pre className="tool-code max-h-[320px] overflow-y-auto">{output}</pre>
              <div className="mt-1 text-right">
                <CopyButton text={output} />
              </div>
            </div>
          ) : null}
        </div>
      ) : null}
      {item.status === 'failed' && item.summary ? (
        <div
          className="mx-3.5 mb-2 line-clamp-2 whitespace-pre-wrap break-words rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-2 py-1 text-xs text-[var(--error)]"
          title={item.summary}
        >
          {item.summary}
        </div>
      ) : null}
      {/* 真实输出预览（ok/unknown 中性 inset 底——收起态即可见，直击"展开后空卡"痛点；
          展开态隐藏防与卡体「输出」段同文两显；failed 走上方红块）；
          unknown 且无输出才「未记录」 */}
      {!open && item.status !== 'failed' && item.summary ? (
        <div
          className="mx-3.5 mb-2 line-clamp-3 whitespace-pre-wrap break-words rounded bg-[var(--tool-inset-bg)] px-2 py-1 font-mono text-[11px] leading-relaxed text-[var(--muted)]"
          title={item.summary}
        >
          {item.summary}
        </div>
      ) : null}
      {!open && item.status === 'unknown' && !item.summary ? (
        // --muted-light：回放孤儿提示是弱文字里需可读的一档（对齐 SubagentCard 等同类用法）
        <div className="mx-3.5 mb-2 text-[11px] text-[var(--muted-light)]">结果未记录</div>
      ) : null}
    </div>
  );
}
