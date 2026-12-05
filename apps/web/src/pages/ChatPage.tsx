import { useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import { useSession, useRunStream } from '@/api/hooks';
import { ChatProvider, useChatState, useChatDispatch } from '@/state/chat';
import { MessageList } from '@/components/MessageList';
import { Composer } from '@/components/Composer';
import { ApprovalCard } from '@/components/ApprovalCard';
import { UsageBar } from '@/components/UsageBar';

export function ChatPage() {
  const { id } = useParams();
  const sessionId = id ?? '';
  return (
    <ChatProvider>
      <ChatInner sessionId={sessionId} />
    </ChatProvider>
  );
}

function ChatInner(props: { sessionId: string }) {
  const client = useApi();
  useSession(client, props.sessionId);
  const state = useChatState();
  const dispatch = useChatDispatch();
  const [approvalBusy, setApprovalBusy] = useState(false);
  const run = useRunStream(client, props.sessionId);

  const onApprovalDecision = (allow: boolean) => {
    if (!state.pendingApproval) return;
    // 审批寻址统一键（终审 F1）：approvalId 填 SSE functionCallId——与桥登记 pending
    // 同键寻址（后端双寻址：call_id 优先，查无回落 request_id）
    const callId = state.pendingApproval.callId;
    setApprovalBusy(true);
    void client
      .httpFetch(`/api/runs/${state.pendingApproval.runId}/approve`, {
        // 对齐 wire::dto::ApprovalDecision{approvalId, approved}（camelCase）
        json: { approvalId: callId, approved: allow },
      })
      .catch(() => {
        // run 已结束竞态：服务端按幂等键丢弃并回执 200+4101（设计 §4.1，经 httpFetch
        // 归一为 ApiError）——前端不恢复卡片防重复审批
      })
      .finally(() => {
        setApprovalBusy(false);
        dispatch({ type: 'approval_done' });
      });
  };

  return (
    <div className="flex h-screen flex-col bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-4 py-2">
        <div className="flex items-center gap-3">
          <Link to="/" className="text-sm text-brand-700">
            ← 返回
          </Link>
          <h1 className="text-sm font-semibold">会话 {props.sessionId.slice(0, 8)}</h1>
        </div>
        <div className="flex items-center gap-4">
          <UsageBar usage={state.usage} />
          <Link to={`/sessions/${props.sessionId}/settings`} className="text-sm text-brand-700">
            会话设置
          </Link>
        </div>
      </header>
      <MessageList items={state.items} />
      {state.pendingApproval ? (
        <ApprovalCard
          approval={state.pendingApproval}
          busy={approvalBusy}
          onDecision={onApprovalDecision}
        />
      ) : null}
      <Composer
        running={state.running}
        onSend={(text) => void run.start(text)}
        onSteer={(text) => void run.steer(text)}
        onCancel={run.cancel}
      />
    </div>
  );
}
