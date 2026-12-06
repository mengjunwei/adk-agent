import { useState } from 'react';

export interface ApprovalCardProps {
  approval: { runId: string; callId: string; tool: string; preview: string };
  busy: boolean;
  /** 决策回调：allow 方向 + remember（"记住该规则"勾选态——仅允许方向由后端消费）。 */
  onDecision(allow: boolean, remember: boolean): void;
}

/** 审批卡：允许/拒绝双按钮 + "记住该规则"勾选（默认不勾）；决策后进入已处理态防重复点击（幂等语义的 UI 反馈）。 */
export function ApprovalCard(props: ApprovalCardProps) {
  const [decided, setDecided] = useState<null | boolean>(null);
  // "记住该规则"（登记项 2）：勾选后允许请求附 remember=true，后端落 standing
  // 常驻规则（下次同类命令免审批卡）；默认不勾——常驻放行必须显式授权
  const [remember, setRemember] = useState(false);
  const decide = (allow: boolean) => {
    setDecided(allow);
    props.onDecision(allow, remember);
  };
  return (
    <div className="border-t border-amber-200 bg-amber-50 px-4 py-3" role="alert">
      <p className="text-sm font-medium text-amber-900">审批请求：{props.approval.tool}</p>
      <p className="mt-1 text-sm text-amber-800">{props.approval.preview}</p>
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
