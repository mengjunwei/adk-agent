// 子会话分屏面板（分屏交互批 + 形态重构批标签页增强）：ChatPage 消息区右侧栏
// ——子代理完整工具流 + 报告全文的精简版子会话渲染。数据流：useSubagentEvents
// 拉子会话 events（快照 sessionId 剥 subagent- 前缀寻址）→ replayToItems 派生
// （与父会话回放同一管线——工具卡/轮次头/报告气泡同形态）→ MessageList 复用
// 渲染（虚拟化/贴底/骨架屏/错误横幅全继承）。
// 头部 = 标签页形态（规格 4 参照：上圆角 tab 块 + 状态图标 + 子代理名 + 七态
// 徽标 + × 关闭——状态元数据 subagentStatusMeta 单源复用 subagentStatus）。
// 运行态 = 消息流末尾的「工作中 N 分 N 秒」行（对齐参照实现：工作状态行是
// 时间线的 loading slot 行、随流滚动——MessageList 按 running/runningSince 渲染；
// 此前是面板底部固定条。终态不渲染零噪音）。
// 悬挂 running 轮次头收尾挂快照状态前提（R2-I2）：子代理快照活跃
// （queued/running/waitingForHuman/parked）时尾部 running 头是真实活动不收尾
// （运行中打开面板的 F2 核心场景——与面板头"运行中"同屏一致）；快照终态
// （completed/failed/cancelled，含缺席 null 的 Q4 原口径）才收尾为"已停止"。
// 收尾为渲染层派生（useMemo 挂快照态）：父频道 SSE 推终态快照（props.snapshot
// 更新）即收敛，无需重拉子会话事件。
import { useCallback, useMemo, useState } from 'react';
import { StatusGlyphIcon, subagentStatusMeta } from '@/components/subagentStatus';
import { MessageList } from '@/components/MessageList';
import type { RememberRequest } from '@/components/InteractionCard';
import {
  closeDanglingRunningTurnHead,
  isTerminalSubagentStatus,
  useChildApprovals,
  useSubagentEvents,
} from '@/api/hooks';
import { useApi } from '@/api/context';
import { ApiError } from '@/api/client';
import type { SubagentSnapshot } from '@/api/types';
import { withInteractionPending, type InteractionDecision } from '@/utils/interaction';

export interface SubagentSessionPanelProps {
  /** 子会话 id（快照 sessionId，`subagent-{uuid}` 形态——hook 内剥前缀寻址） */
  childSessionId: string;
  /** 子代理快照（头部名称/状态/状态条数据源；刷新态快照未回读装载时 null——
   * 头部兜底名） */
  snapshot: SubagentSnapshot | null;
  /** 关闭回调（宿主移除 ?child= query 回单栏） */
  onClose(): void;
  /** 面板宽度百分比（分屏分隔带可拖拽调宽批：宿主按容器宽比例注入，
   * 30%~60% 由宿主钳制；缺席兜 42% 默认——面板独立挂载/旧调用零破坏。
   * 固定 max-w 620px 撤除——比例上限取代绝对像素上限，1366+ 宽屏拖到 60%
   * 不被 620px 悄悄压回；min-w 320px 保留（窄屏可用性下限优先于比例）） */
  widthPct?: number;
}

export function SubagentSessionPanel(props: SubagentSessionPanelProps) {
  const client = useApi();
  const { items, loading, failed } = useSubagentEvents(client, props.childSessionId);
  // 悬挂 running 头收尾挂快照状态前提（R2-I2）：终态（含快照缺席 null）收尾、
  // 活跃不收尾——派生随 props.snapshot 变化重算（父频道 SSE 推终态即收敛）
  const terminal = isTerminalSubagentStatus(props.snapshot?.status);
  const displayItems = useMemo(
    () => (terminal ? closeDanglingRunningTurnHead(items) : items),
    [items, terminal],
  );
  // ── 子任务审批透传（item 337 B2）：快照停靠审批时拉子会话等待表，交互卡
  // 标注升级可操作 pending，决定走 approve 端点（服务端 decide+wake 自动恢复
  // 子 run——面板无需空 resume）。决定回显（乐观落定 parity）：决定已送出即
  // 落 settled 回显，真实终局由 resume 的 tool_call_finished 收口（upsertTool
  // Event settle 臂）
  const waiting = props.snapshot?.status === 'waitingForHuman';
  const {
    pending,
    decide,
    remove: removePending,
  } = useChildApprovals(client, props.childSessionId, waiting);
  const [approvalBusy, setApprovalBusy] = useState(false);
  const [echoes, setEchoes] = useState<Record<string, InteractionDecision>>({});
  const onDecision = useCallback(
    (callId: string, allow: boolean, remember?: RememberRequest) => {
      setApprovalBusy(true);
      void decide(
        callId,
        allow,
        remember ? { tokens: remember.tokens, scope: remember.scope } : undefined,
      )
        .then((ok) => {
          // ok=false（非幂等错误已在 decide 内兜成 false——卡面保持 pending 可重试）
          if (ok) setEchoes((prev) => ({ ...prev, [callId]: allow ? 'allowed' : 'denied' }));
        })
        .finally(() => setApprovalBusy(false));
    },
    [decide],
  );
  const onAnswer = useCallback(
    (callId: string, answer: string, opts?: { declined?: boolean }): Promise<void> => {
      const settle = () => {
        setEchoes((prev) => ({ ...prev, [callId]: opts?.declined ? 'denied' : 'answered' }));
        removePending(callId);
      };
      return client.askAnswer(callId, answer).then(
        () => settle(),
        (err: unknown) => {
          // 4101 幂等回执（run 已结束/条目已清场）同口径落定；其余错误抛回
          // 卡面回退可编辑态（不落定，可重试）
          if (err instanceof ApiError && err.envelope.code === 4101) {
            settle();
            return;
          }
          throw err;
        },
      );
    },
    [client, removePending],
  );
  const viewItems = useMemo(() => {
    let items = withInteractionPending(
      displayItems,
      new Set(pending.map((a) => a.callId)),
      pending,
    );
    if (Object.keys(echoes).length > 0) {
      // 决定回显：decide 成功即行消账等待表（卡回落 held 相位）——回显对「未真实
      // 落定」的卡统一套 settled（pending/held 都覆盖）；resume 回执真实落定
      // （settled + 结果摘要）后回显不再覆盖
      items = items.map((it) =>
        it.kind === 'interaction' && it.phase !== 'settled' && it.callId in echoes
          ? { ...it, phase: 'settled' as const, decision: echoes[it.callId] ?? null }
          : it,
      );
    }
    return items;
  }, [displayItems, pending, echoes]);
  // 快照缺席（刷新态回读未完成）状态兜 'unknown'：subagentStatusMeta 未知值
  // 兜灰直显原串——面板头不空白（协议前向兼容同语义）
  const meta = subagentStatusMeta(props.snapshot?.status ?? 'unknown');
  // 头部名称：快照缺席（刷新态回读未完成/子会话无对应快照）时兜底剥前缀 id
  const name = props.snapshot?.name ?? props.childSessionId.replace(/^subagent-/, '');
  const running = props.snapshot?.status === 'running';
  return (
    <aside
      className="flex min-w-[320px] shrink-0 flex-col overflow-hidden bg-[var(--tool-inset-bg)] shadow-[-8px_0_20px_rgba(0,0,0,0.08)]"
      style={{ width: props.widthPct !== undefined ? `${props.widthPct}%` : '42%' }}
      data-testid="subagent-panel"
      data-status={props.snapshot?.status ?? 'unknown'}
      aria-label="子会话工具流面板"
    >
      {/* 面板头 = 标签页形态（规格 4 参照）：上圆角 tab 块（border-b-0 与面板
          底边框线衔接——标签语义）内 状态图标 + 名称 + 七态徽标 + 关闭钮 */}
      <header
        className="flex min-h-12 shrink-0 items-end border-b border-[var(--border)] px-3 pt-2"
        data-testid="subagent-panel-head"
      >
        <div
          className="flex min-w-0 items-center gap-2 rounded-t-[var(--radius-sm)] border border-b-0 border-[var(--border)] bg-[var(--card)] px-3 py-1.5"
          data-testid="subagent-panel-tab"
        >
          <StatusGlyphIcon glyph={meta.glyph} badge={meta.badge} />
          <span
            className="min-w-0 truncate text-sm font-medium"
            title={props.childSessionId}
            data-testid="subagent-panel-name"
          >
            {name}
          </span>
          <span
            data-testid="subagent-panel-status"
            className="shrink-0 text-xs text-[var(--muted)]"
          >
            {meta.label}
          </span>
          <span className="flex-1" />
          <button
            type="button"
            aria-label="关闭子会话面板"
            data-testid="subagent-panel-close"
            onClick={props.onClose}
            className="flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-full text-[var(--muted)] transition-colors hover:bg-[var(--muted)] hover:text-[var(--text-h)]"
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth={2}
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M18 6 6 18" />
              <path d="m6 6 12 12" />
            </svg>
          </button>
        </div>
      </header>
      {/* 消息流主体：MessageList 复用（装载骨架/失败横幅/贴底滚全继承；items
          走收尾派生 displayItems → 等待表标注/决定回显派生 viewItems——B2 审批
          卡可操作；交互回调装配决定/回答链路，run 类回调不传——子会话无本地
          resume 通道，approve 端点内部闭环） */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* running 透传：子会话事件没有 run 起止行（轮次头是派生层按用户输入
            补的隐式头）——末轮在途由快照状态注入，工具间隙不回落「已工作」；
            runningSince = 快照 createdAt：流尾「工作中 N 分 N 秒」行的实时计时
            源（对齐参照实现 loading slot 行——随流滚动，非面板底部固定条） */}
        <MessageList
          items={viewItems}
          loading={loading}
          loadFailed={failed}
          running={running}
          runningSince={
            props.snapshot?.createdAt ? Date.parse(props.snapshot.createdAt) : undefined
          }
          interactionBusy={approvalBusy}
          onInteractionDecision={onDecision}
          onInteractionAnswer={onAnswer}
        />
      </div>
    </aside>
  );
}
