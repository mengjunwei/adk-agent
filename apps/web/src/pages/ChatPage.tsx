import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import { ApiError } from '@/api/client';
import { useGoalSnapshot, useSession, useRunStream, useSubagentSnapshots } from '@/api/hooks';
import {
  CAPABILITY_GOAL,
  CAPABILITY_SUBAGENT,
  hasCapability,
  useCapabilities,
} from '@/capabilities';
import { ChatProvider, useChatState, useChatDispatch } from '@/state/chat';
import { MessageList } from '@/components/MessageList';
import { Composer } from '@/components/Composer';
import { useTheme } from '@/theme';
import { ApprovalCard } from '@/components/ApprovalCard';
import { BoardNoticeBar } from '@/components/BoardNoticeBar';
import { GoalCard } from '@/components/GoalCard';
import { SubagentCard } from '@/components/SubagentCard';
import { UsageBar } from '@/components/UsageBar';

/**
 * steer 注入轻提示：挂载 3 秒后自动消账（key=note id——同轮多次 steer 各自计时）。
 * 提示文案固定（后端 note 为 "steer {id} 已注入" 内部形态，不直出）。
 * onDone 须传稳定引用（dispatch 包装 useCallback），否则计时被重渲染反复重置。
 */
function SteerNotice(props: { onDone: () => void }) {
  const { onDone } = props;
  useEffect(() => {
    const timer = setTimeout(onDone, 3000);
    return () => clearTimeout(timer);
  }, [onDone]);
  return (
    <div className="mx-4 mb-1 rounded-[var(--radius-sm)] bg-[var(--accent-dim)] px-3 py-1.5 text-xs text-[var(--accent-secondary)]" data-testid="steer-notice">
      已加入当前轮（steer）——模型将在本轮剩余推理中使用
    </div>
  );
}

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
  const { theme, toggle: toggleTheme } = useTheme();
  useSession(client, props.sessionId);
  const state = useChatState();
  const dispatch = useChatDispatch();
  const [approvalBusy, setApprovalBusy] = useState(false);
  const [resumeBusy, setResumeBusy] = useState(false);
  // steer 提示消账稳定引用（SteerNotice 计时器依赖）
  const dismissSteerNote = useCallback(() => dispatch({ type: 'steer_note_dismiss' }), [dispatch]);
  const run = useRunStream(client, props.sessionId);
  // goal 状态卡（Task 10）：health capabilities 无 goal 能力位（未启用/装配降级）
  // 不挂载不回读；装载走 GET 回读，实时刷新走 SSE GoalUpdated（reducer）
  const goalEnabled = hasCapability(useCapabilities(), CAPABILITY_GOAL);
  useGoalSnapshot(client, props.sessionId, goalEnabled);
  // 子代理状态卡（subagent P3 Task 6）：同 goal 口径——能力位门控挂载与回读
  const subagentsEnabled = hasCapability(useCapabilities(), CAPABILITY_SUBAGENT);
  useSubagentSnapshots(client, props.sessionId, subagentsEnabled);

  const onResume = () => {
    setResumeBusy(true);
    void client
      .httpFetch(`/api/sessions/${props.sessionId}/goal`, {
        method: 'PATCH',
        // 恢复入口（仅 paused/budget_limited 卡上可见）：status=active 走服务端
        // resume_goal（解除暂停 + 续跑入队；active 死链经同入口补 enqueue）。
        // 快照刷新不本地回写——装配层 BusGoalSink 的 GoalUpdated 推送为准，防双写
        json: { status: 'active' },
      })
      .catch(() => {
        // 恢复失败静默：busy 复位后按钮恢复可点（服务端状态为准，GET/SSE 兜底）
      })
      .finally(() => setResumeBusy(false));
  };

  const onApprovalDecision = (allow: boolean, remember: boolean) => {
    if (!state.pendingApproval) return;
    // 审批寻址统一键（终审 F1）：approvalId 填 SSE functionCallId——与桥登记 pending
    // 同键寻址（后端双寻址：call_id 优先，查无回落 request_id）
    const callId = state.pendingApproval.callId;
    setApprovalBusy(true);
    void client
      .httpFetch(`/api/runs/${state.pendingApproval.runId}/approve`, {
        // 对齐 wire::dto::ApprovalDecision{approvalId, approved, remember}（camelCase）
        // remember（登记项 2）："记住该规则"勾选态——后端在 approve 成功后落 standing
        // 常驻规则（下次同类命令免审批卡）；deny 路径后端忽略
        json: { approvalId: callId, approved: allow, remember },
      })
      .then(() => {
        // 回填成功（允许/拒绝都一样）→ 立即发起 resume run：框架 RESUME HELD CALLS
        // 段重新 dispatch 挂起调用并消费决定（C2 修复的闭合段——原实现回填后只能
        // 等用户手发新消息才恢复，且挂起 run 收尾即清等待表使回填永远 4101）。
        // 空文本 = 不带新用户输入的恢复 run。
        return run.start('');
      })
      .catch(() => {
        // run 已结束竞态：服务端按幂等键丢弃并回执 200+4101（设计 §4.1，经 httpFetch
        // 归一为 ApiError）——前端不恢复卡片防重复审批；resume 中的 SSE 错误同样在此
        // 兜底不阻断 UI
      })
      .finally(() => {
        setApprovalBusy(false);
        dispatch({ type: 'approval_done' });
      });
  };

  // ask_user 文本回答通道（goal P2）：askAnswer 以 callId 寻址（双寻址 call_id
  // 优先）POST /api/ask-answer。回填成功与 4101 幂等回执（run 已结束/条目已清
  // 场）同口径收卡防重复提交——对齐 approve 流；其余错误原样抛回 ApprovalCard
  // 回退可编辑态提示。**恢复 run 与 approve 分支对称**（流程测试修正：原实现
  // "前端只发不插"漏发空文本 resume run——恢复轮无 SSE 订阅者即静默脱管，回答
  // 后模型回复永不实时显示）：RESUME HELD CALLS 重派挂起调用并消费回填答案。
  const onAskAnswer = (answer: string): Promise<void> => {
    if (!state.pendingApproval) return Promise.resolve();
    return client.askAnswer(state.pendingApproval.callId, answer).then(
      () => {
        dispatch({ type: 'approval_done' });
        // 恢复 run 与 approve 分支对称（流程测试修正）：空文本 resume run 重派
        // 挂起调用并消费回填答案——恢复轮无订阅者即静默脱管，回答后模型回复
        // 永不实时显示。resume SSE 错误兜底吞掉不阻断 UI（对齐 approve）
        return run.start('').catch(() => {});
      },
      (err: unknown) => {
        // 4101 幂等回执（run 已结束/条目已清场）同口径收卡+恢复；其余错误抛回
        // 卡面回退可编辑态（不收卡，可重试）
        if (err instanceof ApiError && err.envelope.code === 4101) {
          dispatch({ type: 'approval_done' });
          return run.start('').catch(() => {});
        }
        throw err;
      },
    );
  };

  return (
    <div className="flex h-screen flex-col bg-[var(--bg)] text-[var(--text)]">
      <header className="flex min-h-12 shrink-0 items-center justify-between gap-3 border-b border-[var(--border)] bg-[linear-gradient(180deg,var(--fade-top-color)_0%,transparent_100%)] px-5 py-2.5">
        <div className="flex items-center gap-3">
          <Link to="/" className="text-sm text-[var(--accent)]">
            ← 返回
          </Link>
          <h1 className="text-sm font-semibold text-[var(--text-h)]">会话 {props.sessionId.slice(0, 8)}</h1>
        </div>
        <div className="flex items-center gap-4">
          <UsageBar usage={state.usage} />
          <button
            type="button"
            aria-label="切换主题"
            title={theme === 'dark' ? '切换到浅色' : '切换到深色'}
            onClick={toggleTheme}
            className="text-sm text-[var(--accent)]"
          >
            {theme === 'dark' ? '☀ 浅色' : '☾ 深色'}
          </button>
          <Link to={`/sessions/${props.sessionId}/settings`} className="text-sm text-[var(--accent)]">
            会话设置
          </Link>
        </div>
      </header>
      {/* board 通知条（登记项 3）：BoardMessageArrived 提示信号的最小消费——
          仅在有通知时挂载，× 关闭走 board_notice_dismiss 消账 */}
      {state.boardNotice ? (
        <BoardNoticeBar
          notice={state.boardNotice}
          onDismiss={() => dispatch({ type: 'board_notice_dismiss' })}
        />
      ) : null}
      <MessageList items={state.items} loading={!state.loaded} loadFailed={state.loadFailed} />
      {/* steer 注入内联提示（steer_accepted 消费）：3 秒自动消退（组件侧计时消账；
          onDone 用 useCallback 稳定引用——内联箭头每次渲染新函数会重置计时器） */}
      {state.steerNote ? (
        <SteerNotice
          key={state.steerNote.id}
          onDone={dismissSteerNote}
        />
      ) : null}
      {goalEnabled && state.goal ? (
        <GoalCard goal={state.goal} busy={resumeBusy} onResume={onResume} />
      ) : null}
      {/* 子代理状态卡（subagent P3 Task 6）：capabilities 无 subagent 能力位
          不挂载不回读；map 顺序按对象键序（回读 created_at 升序 / SSE upsert
          就地更新），卡片挂消息流 map 渲染——树形聚合最小形态 */}
      {subagentsEnabled
        ? Object.values(state.subagents).map((snap) => (
            <SubagentCard key={snap.id} subagent={snap} />
          ))
        : null}
      {state.pendingApproval ? (
        <ApprovalCard
          approval={state.pendingApproval}
          busy={approvalBusy}
          onDecision={onApprovalDecision}
          onAnswer={onAskAnswer}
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
