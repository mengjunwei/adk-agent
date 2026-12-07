import { useState } from 'react';
import { extractAskQuestion } from '@/utils/replayRows';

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

/** 警示三角（内联条 hint 前缀图标，13px stroke 线性——无新依赖的内联 SVG）。 */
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

export interface ApprovalCardProps {
  approval: { runId: string; callId: string; tool: string; preview: string };
  busy: boolean;
  /** 决策回调：allow 方向 + remember（"记住该规则"勾选态——仅允许方向由后端消费）。 */
  onDecision(allow: boolean, remember: boolean): void;
  /** ask_user 文本回答回调（goal P2）：ask 类卡片以多行输入替代双按钮；返回
   * Promise 供组件感知提交结果——reject 时回退可编辑态并提示（4101 幂等回执
   * 已在调用方按成功收卡，不走到本回调的 reject）。 */
  onAnswer?(answer: string): Promise<void>;
}

/** 内联审批条（会话流内联形态——命令行展示 + 紧凑按钮组 + 记住勾选，非悬浮大卡）：
 * 单行 hint（警示三角 + doing 色提示语）+ mono 命令段 + 右侧按钮组（拒绝/允许）；
 * 决策后进入已处理态防重复点击（幂等语义的 UI 反馈）。
 * ask_user 类待审批项走提问条形态（淡蓝底 + 文本输入 + 提交回答），答案经
 * POST /api/ask-answer 回填（运行中文本通道优先 + 停靠轮回填兜底）。 */
export function ApprovalCard(props: ApprovalCardProps) {
  const [decided, setDecided] = useState<null | boolean>(null);
  // "记住该规则"（登记项 2）：勾选后允许请求附 remember=true，后端落 standing
  // 常驻规则（下次同类命令免审批卡）；默认不勾——常驻放行必须显式授权
  const [remember, setRemember] = useState(false);
  // ask 模式状态：受控输入 + 提交在途置灰 + 失败回退提示（hooks 全部顶部无条件
  // 调用——ask 与双按钮两分支只在 JSX 渲染层分流，hook 顺序保持稳定）
  const [answer, setAnswer] = useState('');
  const [answerBusy, setAnswerBusy] = useState(false);
  const [answerError, setAnswerError] = useState<string | null>(null);
  const decide = (allow: boolean) => {
    setDecided(allow);
    props.onDecision(allow, remember);
  };
  const submitAnswer = () => {
    const text = answer.trim();
    // 空白串不提交（后端停靠回填口径：空白 = 无有效回答，4101 拒收——前端提前拦）
    if (!props.onAnswer || !text || answerBusy) return;
    setAnswerBusy(true);
    setAnswerError(null);
    props
      .onAnswer(text)
      .then(() => {
        // 成功后调用方随即收卡（approval_done）；置灰兜底防卸载前的重入
        setAnswerBusy(false);
      })
      .catch(() => {
        setAnswerBusy(false);
        setAnswerError('提交失败，请重试');
      });
  };

  const isAsk = props.approval.tool === ASK_USER_TOOL;
  if (isAsk) {
    return (
      <div
        className="flex flex-col gap-2 border-t border-[var(--border)] bg-[rgba(59,130,246,0.06)] px-[14px] py-[10px]"
        role="alert"
      >
        <div className="flex items-start gap-1.5 text-[13px] font-semibold leading-[1.5] text-[var(--text)]">
          <AlertTriangle />
          <span className="whitespace-pre-wrap">{formatPreview(props.approval.tool, props.approval.preview)}</span>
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
        {/* 提交中/成功收卡前置灰防重复提交；空白文本禁用（与后端拒收口径对称） */}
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
        {answerError ? (
          <p className="text-xs text-[var(--error)]">{answerError}</p>
        ) : null}
      </div>
    );
  }
  const cmd = commandOf(props.approval.preview);
  return (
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
          {formatPreview(props.approval.tool, props.approval.preview)}
        </p>
      )}
      {/* 勾选随决策按钮一起禁用（决策后规则选择已定，防决策后改勾造成语义歧义） */}
      <label className="flex items-center gap-1.5 text-xs text-[var(--muted-light)]">
        <input
          type="checkbox"
          checked={remember}
          disabled={props.busy || decided !== null}
          onChange={(e) => setRemember(e.target.checked)}
        />
        记住该规则（总是允许此类命令）
      </label>
      {/* 决策后双按钮保持渲染但禁用（防重复点击），并叠加已处理文案反馈 */}
      <div className="ml-auto flex gap-2">
        <button
          type="button"
          className="apv-btn deny"
          disabled={props.busy || decided !== null}
          onClick={() => decide(false)}
        >
          拒绝
        </button>
        <button
          type="button"
          className="apv-btn allow"
          disabled={props.busy || decided !== null}
          onClick={() => decide(true)}
        >
          允许执行
        </button>
      </div>
      {decided !== null ? (
        <p className="basis-full px-1 text-xs text-[var(--muted)]">
          已{decided ? '允许' : '拒绝'}，等待执行继续…
        </p>
      ) : null}
    </div>
  );
}
