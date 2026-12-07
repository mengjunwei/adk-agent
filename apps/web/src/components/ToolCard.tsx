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
 * 复制按钮：navigator.clipboard.writeText + 「已复制」反馈 1s（对齐 cortex copy-btn——
 * 低调文本钮，hover 提亮；剪贴板不可用时静默失败不炸 UI）。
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
      className="shrink-0 cursor-pointer rounded px-1.5 py-0.5 text-[11px] text-slate-400 transition-colors hover:bg-slate-200/70 hover:text-slate-600"
      data-testid="copy-btn"
      onClick={onCopy}
    >
      {copied ? '已复制' : '复制'}
    </button>
  );
}

/** 卡体段标签（参数/输出——cortex section-label 同语义的 tailwind 版）。 */
function SectionLabel(props: { text: string }) {
  return (
    <div className="mb-1 text-[10px] font-bold tracking-wider text-slate-400">{props.text}</div>
  );
}

/** 展开体各形态专段已占用的参数键（其余键进「参数」段，不重复展示）。 */
function shownKeysOf(kind: 'shell' | 'file' | 'params'): string[] {
  if (kind === 'shell') return ['command', 'cmd'];
  if (kind === 'file') return ['path', 'file_path', 'file', 'content'];
  return [];
}

/** 代码/输出 pre 通用样式：等宽、内部滚动（超高 max-h 320 对齐 cortex diff-section）。 */
const PRE_CLS =
  'm-0 max-h-[320px] overflow-y-auto whitespace-pre-wrap break-all rounded bg-slate-100 p-2 font-mono text-xs leading-relaxed text-slate-700';

/**
 * 工具卡（语义化 + 可展开卡体，对齐 cortex ToolCallCard）：
 * 主行 = 工具图标 + 语义标题（shell 显示命令、文件类显示路径，等宽截断、title 悬浮看全文）
 * + 右侧状态标记 + chevron；点击主行展开卡体——shell 命令块（$ 前缀 + 2 行钳制 +
 * 展开全部）、文件路径/内容块、其余工具参数段、输出块（流式 ok summary）与复制按钮。
 * 状态承载：running 渐变动词（无 spinner pill）/ ok 静默 ✓ / failed 红显错误摘要 /
 * unknown 中性灰（回放孤儿：结果未记录，恒已结束）。
 * inGroup：组内子卡隐藏前导图标与状态标记（组头 pill/对勾已承载，逐卡重复是噪音——
 * 对齐 cortex .group-body 内 icon 隐藏）；展开体保留（组内单卡展开看命令/输出）。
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
      className="my-1.5 max-w-full rounded-lg border border-slate-200 bg-slate-50 px-3 py-1.5 text-sm"
      data-testid="tool-card"
      data-status={item.status}
    >
      <button
        type="button"
        className="flex w-full cursor-pointer items-center gap-2 rounded text-left"
        aria-expanded={canExpand ? open : undefined}
        data-testid="tool-card-head"
        onClick={() => canExpand && setOpen((v) => !v)}
      >
        {!inGroup ? <ToolIcon tool={item.tool} className="shrink-0 text-slate-400" /> : null}
        <span
          className={`min-w-0 truncate font-mono text-xs ${
            item.status === 'failed' ? 'text-red-700' : 'text-slate-600'
          }`}
          title={title}
        >
          {item.status === 'running' ? (
            <span className="gradient-flow-text font-medium">{runningLabel(item.tool)}</span>
          ) : (
            title
          )}
        </span>
        {!inGroup && item.status === 'ok' ? (
          <span className="ml-auto shrink-0 text-xs font-bold leading-none text-emerald-600">✓</span>
        ) : null}
        {!inGroup && item.status === 'failed' ? (
          <span className="ml-auto shrink-0 text-xs font-bold leading-none text-red-600">✕</span>
        ) : null}
        {/* 展开箭头（cortex expand-arrow 同款 ▸ 旋转）；无可展开内容不渲染（安静一行）。
            右缘推挤：有状态标记（✓/✕）时由标记 ml-auto 负责，否则箭头自己 ml-auto
           （unknown 的「结果未记录」在卡底，不占主行） */}
        {canExpand ? (
          <span
            className={`shrink-0 text-[10px] text-slate-400 transition-transform ${
              open ? 'rotate-90' : ''
            } ${!inGroup && (item.status === 'ok' || item.status === 'failed') ? '' : 'ml-auto'}`}
            data-testid="tool-card-chevron"
          >
            ▸
          </span>
        ) : null}
      </button>
      {open && canExpand ? (
        <div className="mt-1.5 space-y-1.5 border-t border-slate-200 pt-1.5" data-testid="tool-card-body">
          {/* shell 命令块：$ 提示符 + 等宽命令（2 行钳制 + 展开全部）+ 复制 */}
          {cmd ? (
            <div className="rounded bg-slate-100 px-2 py-1.5" data-testid="tool-card-cmd">
              <div className="flex items-start gap-1.5">
                <span className="shrink-0 select-none font-mono text-xs font-bold leading-relaxed text-emerald-600">
                  $
                </span>
                <code
                  className={`min-w-0 flex-1 break-all font-mono text-xs leading-relaxed whitespace-pre-wrap text-slate-700 ${
                    !cmdFull && clampCmd ? 'line-clamp-2' : ''
                  }`}
                >
                  {cmd}
                </code>
                <CopyButton text={cmd} />
              </div>
              {clampCmd ? (
                <button
                  type="button"
                  className="mt-0.5 cursor-pointer text-[11px] text-slate-400 transition-colors hover:text-slate-600"
                  data-testid="tool-card-cmd-toggle"
                  onClick={() => setCmdFull((v) => !v)}
                >
                  {cmdFull ? '收起' : '展开全部'}
                </button>
              ) : null}
            </div>
          ) : null}
          {/* 文件类：路径行（等宽截断 + 复制） */}
          {path ? (
            <div className="flex items-center gap-1.5" data-testid="tool-card-path">
              <span className="shrink-0 text-[10px] font-bold tracking-wider text-slate-400">
                路径
              </span>
              <span className="min-w-0 flex-1 truncate font-mono text-xs text-slate-600" title={path}>
                {path}
              </span>
              <CopyButton text={path} />
            </div>
          ) : null}
          {/* 文件内容块（write_file args.content——只读 pre + 复制） */}
          {content ? (
            <div data-testid="tool-card-content">
              <SectionLabel text="内容" />
              <div className="relative">
                <pre className={PRE_CLS}>{content}</pre>
                <div className="mt-1 text-right">
                  <CopyButton text={content} />
                </div>
              </div>
            </div>
          ) : null}
          {/* 其余参数段（剔除专段键后 JSON null,2 格式化 + 复制） */}
          {paramsJson ? (
            <div data-testid="tool-card-params">
              <SectionLabel text="参数" />
              <pre className={PRE_CLS}>{paramsJson}</pre>
              <div className="mt-1 text-right">
                <CopyButton text={paramsJson} />
              </div>
            </div>
          ) : null}
          {/* 输出块（流式完成 summary——shell 输出/read 文本等，滚动 + 复制） */}
          {output ? (
            <div data-testid="tool-card-output">
              <SectionLabel text="输出" />
              <pre className={PRE_CLS}>{output}</pre>
              <div className="mt-1 text-right">
                <CopyButton text={output} />
              </div>
            </div>
          ) : null}
        </div>
      ) : null}
      {item.status === 'failed' && item.summary ? (
        <div
          className="mt-1 line-clamp-2 whitespace-pre-wrap break-words rounded bg-red-50 px-2 py-1 text-xs text-red-700"
          title={item.summary}
        >
          {item.summary}
        </div>
      ) : null}
      {/* 真实输出预览（ok/unknown 中性灰——收起态即可见，直击"展开后空卡"痛点；
          展开态隐藏防与卡体「输出」段同文两显；failed 走上方红块）；
          unknown 且无输出才「未记录」 */}
      {!open && item.status !== 'failed' && item.summary ? (
        <div
          className="mt-1 line-clamp-3 whitespace-pre-wrap break-words rounded bg-slate-100 px-2 py-1 font-mono text-[11px] text-slate-500"
          title={item.summary}
        >
          {item.summary}
        </div>
      ) : null}
      {!open && item.status === 'unknown' && !item.summary ? (
        <div className="mt-1 text-[11px] text-slate-400">结果未记录</div>
      ) : null}
    </div>
  );
}
