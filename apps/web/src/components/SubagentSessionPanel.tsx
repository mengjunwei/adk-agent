// 子会话分屏面板（分屏交互批 + 形态重构批标签页增强）：ChatPage 消息区右侧栏
// ——子代理完整工具流 + 报告全文的精简版子会话渲染。数据流：useSubagentEvents
// 拉子会话 events（快照 sessionId 剥 subagent- 前缀寻址）→ replayToItems 派生
// （与父会话回放同一管线——工具卡/轮次头/报告气泡同形态）→ MessageList 复用
// 渲染（虚拟化/贴底/骨架屏/错误横幅全继承）。
// 头部 = 标签页形态（规格 4 参照：上圆角 tab 块 + 状态图标 + 子代理名 + 七态
// 徽标 + × 关闭——状态元数据 subagentStatusMeta 单源复用 subagentStatus）。
// 底部 = 状态条（规格 4 参照：快照 running 时「工作中 N 分 N 秒」1s tick 实时
// 计时——useElapsedText 单源复用活跃胶囊 hook；终态不挂载零噪音）。
// 悬挂 running 轮次头收尾挂快照状态前提（R2-I2）：子代理快照活跃
// （queued/running/waitingForHuman/parked）时尾部 running 头是真实活动不收尾
// （运行中打开面板的 F2 核心场景——与面板头"运行中"同屏一致）；快照终态
// （completed/failed/cancelled，含缺席 null 的 Q4 原口径）才收尾为"已停止"。
// 收尾为渲染层派生（useMemo 挂快照态）：父频道 SSE 推终态快照（props.snapshot
// 更新）即收敛，无需重拉子会话事件。
import { useMemo } from 'react';
import { StatusGlyphIcon, subagentStatusMeta } from '@/components/subagentStatus';
import { useElapsedText } from '@/components/SubagentActivityPill';
import { MessageList } from '@/components/MessageList';
import {
  closeDanglingRunningTurnHead,
  isTerminalSubagentStatus,
  useSubagentEvents,
} from '@/api/hooks';
import { useApi } from '@/api/context';
import type { SubagentSnapshot } from '@/api/types';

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
  // 快照缺席（刷新态回读未完成）状态兜 'unknown'：subagentStatusMeta 未知值
  // 兜灰直显原串——面板头不空白（协议前向兼容同语义）
  const meta = subagentStatusMeta(props.snapshot?.status ?? 'unknown');
  // 头部名称：快照缺席（刷新态回读未完成/子会话无对应快照）时兜底剥前缀 id
  const name = props.snapshot?.name ?? props.childSessionId.replace(/^subagent-/, '');
  // 底部状态条计时（快照 running 时挂载——hook 顶层调用条件在渲染层落地）
  const elapsed = useElapsedText(props.snapshot?.createdAt ?? null);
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
      {/* 消息流主体：MessageList 纯展示复用（不传交互/run 回调——子会话只读，
          装载骨架/失败横幅/贴底滚全继承；loading 由 hook 承载；items 走收尾
          派生 displayItems——R2-I2 快照态前提） */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <MessageList items={displayItems} loading={loading} loadFailed={failed} />
      </div>
      {/* 底部状态条（规格 4 参照）：快照 running 时「工作中 N 分 N 秒」1s tick
          实时计时（旋转小环活动锚——与面板头运行中同屏一致）；终态不挂载 */}
      {running ? (
        <footer
          className="flex shrink-0 items-center gap-2 border-t border-[var(--border)] px-4 py-1.5"
          data-testid="subagent-panel-statusbar"
        >
          <svg
            width="12"
            height="12"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth={2.5}
            strokeLinecap="round"
            strokeLinejoin="round"
            className="shrink-0 text-[var(--doing)] motion-safe:animate-spin"
            aria-hidden="true"
          >
            <path d="M21 12a9 9 0 1 1-6.219-8.56" />
          </svg>
          <span
            data-testid="subagent-panel-elapsed"
            className="text-xs tabular-nums text-[var(--muted)]"
          >
            工作中 {elapsed}
          </span>
        </footer>
      ) : null}
    </aside>
  );
}
