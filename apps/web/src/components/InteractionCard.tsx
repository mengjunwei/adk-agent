import { useState } from 'react';
import type { InteractionItem } from '@/utils/interaction';
import { extractAskQuestion } from '@/utils/replayRows';
import { toolTitle } from '@/utils/toolDisplay';
import { ToolIcon } from '@/utils/toolIcon';

/** ask_user 待审批项的 tool 名判定键（与 builtin-tools ask_user 工具名同源——SSE
 * approval_requested.tool 与等待表 tool 字段均携带该名）。 */
export const ASK_USER_TOOL = 'ask_user';

/** preview 友好化（流程测试用户反馈：原始 JSON 串直显 `{"question":""}` 不可读）。
 * 契约：preview 是工具入参的 JSON 串（桥登记面）——按已知键提取语义行；ask_user
 * 走双键提取（`{"questions": "[{question:...}]"}` JSON 串数组取首项 / `{"question":""}`
 * 直挂——真机 01a24dcf 行 13/19 两形态并存）；解析失败原样透传（plain text 契约
 * 兼容）；未知对象键格式化缩进（多行可读）。 */
export function formatPreview(tool: string, preview: string): string {
  let parsed: unknown;
  try {
    parsed = JSON.parse(preview);
  } catch {
    return preview;
  }
  if (!parsed || typeof parsed !== 'object') return String(parsed);
  const o = parsed as Record<string, unknown>;
  if (tool === ASK_USER_TOOL) {
    const q = extractAskQuestion(o);
    return q || '（模型未附带问题文本——可直接输入你的指示）';
  }
  if (typeof o['command'] === 'string') return `命令：${o['command']}`;
  if (typeof o['path'] === 'string') return `路径：${o['path']}`;
  if (typeof o['file_path'] === 'string') return `文件：${o['file_path']}`;
  // 空对象（模型侧参数缺失发出的空命令——真机常见）：给人话不给 {}
  if (Object.keys(o).length === 0) return '（命令为空——模型侧参数缺失，可直接拒绝）';
  return JSON.stringify(o, null, 2);
}

/** 提取入参命令原文（内联条 mono 命令段展示；非命令类审批返回空串）。 */
function commandOf(preview: string): string {
  const text = formatPreview('shell', preview);
  return text.startsWith('命令：') ? text.slice(3) : '';
}

/** 警示三角（审批 hint 前缀图标，13px stroke 线性——无新依赖的内联 SVG）。 */
function AlertTriangle() {
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className="shrink-0"
    >
      <path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z" />
      <path d="M12 9v4" />
      <path d="M12 17h.01" />
    </svg>
  );
}

/** 卡体段标签（提问/回答/参数——section-label 同语义：10px 粗体大写字距微标签）。 */
function SectionLabel(props: { text: string }) {
  return (
    <div className="mb-1 text-[10px] font-bold tracking-[0.8px] text-[var(--muted)] uppercase">
      {props.text}
    </div>
  );
}

/** 状态药丸（头部右侧生命周期标记——色系按阶段语义分档）。 */
function StatusPill(props: { text: string; tone: 'doing' | 'done' | 'error' | 'muted' | 'ask' }) {
  const tone = props.tone;
  const cls =
    tone === 'done'
      ? 'border-[rgba(16,185,129,0.3)] bg-[rgba(16,185,129,0.14)] text-[var(--done)]'
      : tone === 'error'
        ? 'border-[rgba(239,68,68,0.3)] bg-[rgba(239,68,68,0.14)] text-[var(--error)]'
        : tone === 'doing'
          ? 'border-[rgba(245,158,11,0.35)] bg-[rgba(245,158,11,0.12)] text-[var(--doing)]'
          : tone === 'ask'
            ? 'border-[rgba(59,130,246,0.3)] bg-[rgba(59,130,246,0.14)] text-[var(--accent-secondary)]'
            : 'border-[var(--border)] bg-[var(--tool-inset-bg)] text-[var(--muted)]';
  return (
    <span
      className={`ml-auto inline-flex shrink-0 items-center rounded-full border px-2.5 py-px text-[11px] font-bold leading-none ${cls}`}
      data-testid="interaction-pill"
    >
      {props.text}
    </span>
  );
}

export interface InteractionCardProps {
  item: InteractionItem;
  busy?: boolean;
  /** 决策回调（exec pending 态渲染按钮组时挂）：allow 方向 + remember（"记住该
   * 规则"勾选态——仅允许方向由后端消费）。 */
  onDecision?(allow: boolean, remember: boolean): void;
  /** ask_user 文本回答回调（pending ask 态渲染输入框时挂）：返回 Promise 供组件
   * 感知提交结果——reject 时回退可编辑态并提示（4101 幂等回执已在调用方按成功
   * 落定，不走到本回调的 reject）。 */
  onAnswer?(answer: string): Promise<void>;
}

/**
 * 交互生命周期卡（一次 ask_user 提问 / shell 审批调用的单卡全生命周期，对齐
 * cortex "同一调用一张卡"）：
 * - pending 交互态：ask=问题 + 回答输入框（原 ApprovalCard ask 形态，淡蓝底）；
 *   exec=审批 hint + $ 命令段 + 记住勾选 + 拒绝/允许按钮组（原 ApprovalCard 形态，
 *   淡黄底）——role=alert 保留可及性语义；
 * - settled 摘要态：ask=「提问 → 回答」双段卡（回答文本结构性取得时回显，无文本
 *   落"已回答"）；exec=命令单行 + 已允许/已拒绝药丸（结果摘要/拒绝原因随附）；
 * - held 孤儿等待态：中性"等待用户回答"（挂起证据在、等待表无——渲染层标注后
 *   升级 pending 交互态）；
 * - unknown 审批行孤儿态：灰色"审批已处理"（原灰条语义，仅审批行证据时出现）。
 */
export function InteractionCard(props: InteractionCardProps) {
  const { item } = props;
  // "记住该规则"（登记项 2）：勾选后允许请求附 remember=true，后端落 standing
  // 常驻规则（下次同类命令免审批卡）；默认不勾——常驻放行必须显式授权
  const [remember, setRemember] = useState(false);
  // ask 模式状态：受控输入 + 提交在途置灰 + 失败回退提示（hooks 全部顶部无条件
  // 调用——ask 与其余相位只在 JSX 渲染层分流，hook 顺序保持稳定）
  const [answer, setAnswer] = useState('');
  const [answerBusy, setAnswerBusy] = useState(false);
  const [answerError, setAnswerError] = useState<string | null>(null);
  const submitAnswer = () => {
    const text = answer.trim();
    // 空白串不提交（后端停靠回填口径：空白 = 无有效回答，4101 拒收——前端提前拦）
    if (!props.onAnswer || !text || answerBusy) return;
    setAnswerBusy(true);
    setAnswerError(null);
    props
      .onAnswer(text)
      .then(() => {
        // 成功后调用方随即乐观落定（interaction_settled）；置灰兜底防卸载前重入
        setAnswerBusy(false);
      })
      .catch(() => {
        setAnswerBusy(false);
        setAnswerError('提交失败，请重试');
      });
  };

  // 展示 prompt 兜底链：结构化字段 → 参数/preview 友好化 → 占位文案
  const promptText =
    item.type === 'ask'
      ? item.question || formatPreview(item.tool, item.args ?? '') || '（模型未附带问题文本）'
      : item.command || formatPreview(item.tool, item.args ?? '');
  // exec 头部语义标题（命令可知时带命令；体段命令块承载原文，头部不重复）
  const execTitle = item.command ? toolTitle(item.tool, item.args) : item.tool || '工具调用';
  // exec 体段命令块内容：命令原文 → 参数/preview 友好化（模型空参/缺参的兜底可见）
  const hasArgs = Boolean((item.args ?? '').trim()) && (item.args ?? '').trim() !== '{}';
  const execBody = item.command || (hasArgs ? formatPreview(item.tool, item.args ?? '') : '');
  // ask 头部通用标题（问题正文只在体段渲染——单处呈现防重复）
  const askHead = '向用户提问';

  // ── pending 交互态：ask 输入框 / exec 按钮组（原 ApprovalCard 能力全保留）──
  if (item.phase === 'pending') {
    if (item.type === 'ask') {
      return (
        <div
          className="group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--accent)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)]"
          data-testid="interaction-card"
          data-phase="pending"
          data-type="ask"
        >
          <div
            className="flex items-center gap-2.5 px-3.5 py-2 text-xs"
            data-testid="interaction-card-head"
          >
            <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
              <ToolIcon tool={item.tool} />
            </span>
            <span className="min-w-0 truncate font-bold text-[var(--text-h)]" title={promptText}>
              {askHead}
            </span>
            <StatusPill text="等待你的回答" tone="ask" />
          </div>
          <div
            className="flex flex-col gap-2 border-t border-[var(--border)] bg-[rgba(59,130,246,0.06)] px-[14px] py-[10px]"
            role="alert"
          >
            <div className="flex items-start gap-1.5 text-[13px] font-semibold leading-[1.5] text-[var(--text)]">
              <AlertTriangle />
              <span className="whitespace-pre-wrap">{promptText}</span>
            </div>
            <textarea
              aria-label="回答输入框"
              rows={2}
              value={answer}
              placeholder="输入你的回答…"
              disabled={props.busy || answerBusy}
              onChange={(e) => setAnswer(e.target.value)}
              className="w-full resize-y rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs text-[var(--text)] outline-none focus:border-[var(--accent)] disabled:opacity-50"
            />
            {/* 提交中/成功落定前置灰防重复提交；空白文本禁用（与后端拒收口径对称） */}
            <div className="flex justify-end gap-2">
              <button
                type="button"
                className="apv-btn allow"
                disabled={props.busy || answerBusy || !answer.trim()}
                onClick={submitAnswer}
              >
                提交回答
              </button>
            </div>
            {answerError ? <p className="text-xs text-[var(--error)]">{answerError}</p> : null}
          </div>
        </div>
      );
    }
    const cmd = item.command || commandOf(item.args ?? '');
    return (
      <div
        className="group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--doing)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)]"
        data-testid="interaction-card"
        data-phase="pending"
        data-type="exec"
      >
        <div
          className="flex items-center gap-2.5 px-3.5 py-2 text-xs"
          data-testid="interaction-card-head"
        >
          <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
            <ToolIcon tool={item.tool} />
          </span>
          <span className="min-w-0 truncate font-bold text-[var(--text-h)]" title={execTitle}>
            {execTitle}
          </span>
          <StatusPill text="等待审批" tone="doing" />
        </div>
        <div
          className="flex flex-wrap items-center gap-2.5 border-t border-[var(--border)] bg-[rgba(245,158,11,0.06)] px-[14px] py-[10px]"
          role="alert"
        >
          <div className="flex min-w-0 flex-1 items-center gap-1.5 text-xs font-semibold text-[var(--doing)]">
            <AlertTriangle />
            <span className="shrink-0">该命令不在安全白名单，需审批后执行</span>
          </div>
          {/* 命令段：$ 提示符 + 等宽原文（换行可读，非命令类审批回落 preview 全文） */}
          {cmd ? (
            <code className="min-w-0 flex-1 basis-full break-all px-1 py-0.5 font-mono text-xs leading-relaxed text-[var(--text)]">
              <span className="mr-1.5 font-bold text-[var(--done)]">$</span>
              {cmd}
            </code>
          ) : (
            <p className="min-w-0 flex-1 basis-full whitespace-pre-wrap break-words px-1 font-mono text-xs leading-relaxed text-[var(--text)]">
              {formatPreview(item.tool, item.args ?? '')}
            </p>
          )}
          {/* 勾选随决策按钮一起禁用（决策后规则选择已定，防决策后改勾造成语义歧义） */}
          <label className="flex items-center gap-1.5 text-xs text-[var(--muted-light)]">
            <input
              type="checkbox"
              checked={remember}
              disabled={props.busy}
              onChange={(e) => setRemember(e.target.checked)}
            />
            记住该规则（总是允许此类命令）
          </label>
          <div className="ml-auto flex gap-2">
            <button
              type="button"
              className="apv-btn deny"
              disabled={props.busy}
              onClick={() => props.onDecision?.(false, remember)}
            >
              拒绝
            </button>
            <button
              type="button"
              className="apv-btn allow"
              disabled={props.busy}
              onClick={() => props.onDecision?.(true, remember)}
            >
              允许执行
            </button>
          </div>
        </div>
      </div>
    );
  }

  // ── 终态/等待态：摘要卡（头部状态药丸 + 有信息量的体段）──
  const pill =
    item.phase === 'held'
      ? { text: '等待用户回答', tone: 'muted' as const }
      : item.phase === 'unknown'
        ? { text: '审批已处理', tone: 'muted' as const }
        : item.decision === 'allowed'
          ? { text: '已允许', tone: 'done' as const }
          : item.decision === 'denied'
            ? { text: '已拒绝', tone: 'error' as const }
            : item.decision === 'answered'
              ? { text: '已回答', tone: 'done' as const }
              : { text: '已处理', tone: 'muted' as const };
  const showCommand = item.type === 'exec' && Boolean(execBody);
  // 结果段仅 exec 渲染（拒绝原因/执行输出/失败详情）——ask 的 resultSummary 是
  // {answer,question} 回显 JSON，与双段正文同文两显（cortex ask-done 同口径省略）
  const showResult = item.type === 'exec' && item.phase === 'settled' && Boolean(item.resultSummary);
  const showAskBody = item.type === 'ask' && Boolean(promptText);
  return (
    <div
      className="group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)] transition-[border-color,box-shadow] duration-200 hover:border-[var(--border-hover)]"
      data-testid="interaction-card"
      data-phase={item.phase}
      data-type={item.type}
    >
      <div
        className="flex items-center gap-2.5 px-3.5 py-2 text-xs"
        data-testid="interaction-card-head"
      >
        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
          <ToolIcon tool={item.tool} />
        </span>
        <span
          className={`min-w-0 truncate font-bold ${
            item.decision === 'denied' ? 'text-[var(--error)]' : 'text-[var(--text-h)]'
          }`}
          title={item.type === 'ask' ? promptText : execTitle}
        >
          {item.type === 'ask' ? askHead : execTitle}
        </span>
        <StatusPill text={pill.text} tone={pill.tone} />
      </div>
      {/* ask settled/held/unknown：问题段（settled 追加回答段——提交后答案回显，原三处
          散落不回显的终结；其余相位只显示问题） */}
      {showAskBody ? (
        <div className="space-y-2.5 border-t border-[var(--border)] px-3.5 py-2.5">
          <div>
            <SectionLabel text="提问" />
            <p className="whitespace-pre-wrap break-words text-[13px] leading-relaxed text-[var(--text)]">
              {promptText}
            </p>
          </div>
          {item.phase === 'settled' ? (
            <div>
              <SectionLabel text="回答" />
              <p
                className={`whitespace-pre-wrap break-words text-[13px] leading-relaxed ${
                  item.answer ? 'text-[var(--text-h)]' : 'text-[var(--muted)]'
                }`}
                data-testid="interaction-answer"
              >
                {item.answer || '已回答'}
              </p>
            </div>
          ) : null}
        </div>
      ) : null}
      {/* exec settled/held/unknown：命令段（$ 等宽原文；缺参时参数/preview 友好化兜底） */}
      {showCommand ? (
        <div className="border-t border-[var(--border)] px-3.5 py-2">
          <code
            className="block break-all font-mono text-xs leading-relaxed text-[var(--text)]"
            data-testid="interaction-command"
          >
            <span className="mr-1.5 font-bold text-[var(--done)]">$</span>
            {execBody}
          </code>
        </div>
      ) : null}
      {/* exec 结果段：拒绝原因 / 执行输出 / 失败详情（失败红显） */}
      {showResult ? (
        <div
          className={`mx-3.5 mb-2 mt-0.5 line-clamp-3 whitespace-pre-wrap break-words rounded-[var(--radius-sm)] px-2 py-1 font-mono text-[11px] leading-relaxed ${
            item.resultIsError
              ? 'bg-[var(--error-dim)] text-[var(--error)]'
              : 'bg-[var(--tool-inset-bg)] text-[var(--muted)]'
          }`}
          title={item.resultSummary}
          data-testid="interaction-result"
        >
          {item.resultSummary}
        </div>
      ) : null}
    </div>
  );
}
