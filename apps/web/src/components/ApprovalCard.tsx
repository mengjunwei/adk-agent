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
  return JSON.stringify(o, null, 2);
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

/** 审批卡：允许/拒绝双按钮 + "记住该规则"勾选（默认不勾）；决策后进入已处理态防重复点击（幂等语义的 UI 反馈）。
 * ask_user 类待审批项（tool === 'ask_user'）走文本回答模式：多行输入 + 提交回答，
 * 答案经 POST /api/ask-answer 回填（运行中文本通道优先 + 停靠轮回填兜底），run
 * 恢复由服务端经 SSE 自然推进——前端只发不插。 */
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
      <div className="border-t border-amber-200 bg-amber-50 px-4 py-3" role="alert">
        <p className="text-sm font-medium text-amber-900">智能体提问</p>
        <p className="mt-1 whitespace-pre-wrap text-sm text-amber-800">
          {formatPreview(props.approval.tool, props.approval.preview)}
        </p>
        <textarea
          aria-label="回答输入框"
          rows={3}
          value={answer}
          placeholder="输入你的回答…"
          disabled={props.busy || answerBusy}
          onChange={(e) => setAnswer(e.target.value)}
          className="mt-2 w-full rounded-md border border-amber-300 px-3 py-2 text-sm text-amber-900 focus:outline-none focus:ring-1 focus:ring-brand-500 disabled:opacity-50"
        />
        {/* 提交中/成功收卡前置灰防重复提交；空白文本禁用（与后端拒收口径对称） */}
        <div className="mt-2 flex gap-2">
          <button
            type="button"
            disabled={props.busy || answerBusy || !answer.trim()}
            className="rounded-md bg-brand-500 px-4 py-1.5 text-sm text-white disabled:opacity-50"
            onClick={submitAnswer}
          >
            提交回答
          </button>
        </div>
        {answerError ? <p className="mt-2 text-xs text-red-700">{answerError}</p> : null}
      </div>
    );
  }
  return (
    <div className="border-t border-amber-200 bg-amber-50 px-4 py-3" role="alert">
      <p className="text-sm font-medium text-amber-900">审批请求 · {props.approval.tool}</p>
      <p className="mt-1 whitespace-pre-wrap text-sm text-amber-800">
        {formatPreview(props.approval.tool, props.approval.preview)}
      </p>
      {/* 勾选随决策按钮一起禁用（决策后规则选择已定，防决策后改勾造成语义歧义） */}
      <label className="mt-2 flex items-center gap-2 text-sm text-amber-900">
        <input
          type="checkbox"
          checked={remember}
          disabled={props.busy || decided !== null}
          onChange={(e) => setRemember(e.target.checked)}
        />
        记住该规则（总是允许此类命令）
      </label>
      {/* 决策后双按钮保持渲染但禁用（防重复点击），并叠加已处理文案反馈 */}
      <div className="mt-2 flex gap-2">
        <button
          type="button"
          disabled={props.busy || decided !== null}
          className="rounded-md bg-brand-500 px-4 py-1.5 text-sm text-white disabled:opacity-50"
          onClick={() => decide(true)}
        >
          允许
        </button>
        <button
          type="button"
          disabled={props.busy || decided !== null}
          className="rounded-md border border-red-300 px-4 py-1.5 text-sm text-red-700 disabled:opacity-50"
          onClick={() => decide(false)}
        >
          拒绝
        </button>
      </div>
      {decided !== null ? (
        <p className="mt-2 text-xs text-amber-700">已{decided ? '允许' : '拒绝'}，等待执行继续…</p>
      ) : null}
    </div>
  );
}
