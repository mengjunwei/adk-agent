// board 通知条（登记项 3）最小 UI：BoardMessageArrived SSE 变体的"提示信号"
// 消费端——board 定位是纯后台智能体协作调度，无板 UI 与只读端点，本组件仅展示
// 最近一条板通知摘要（来源会话 + 频道 + 到达时间），点击展开 preview，
// × 关闭即消账（通知信号不持久化，重进会话即消失）。
import { useState } from 'react';
import type { BoardNotice } from '@/state/chat';

export interface BoardNoticeBarProps {
  /** 最近一条板通知摘要（reducer board_message_arrived 分支产出）。 */
  notice: BoardNotice;
  /** 关闭回调（dispatch board_notice_dismiss 清空 ChatState.boardNotice）。 */
  onDismiss(): void;
}

/** board 通知条：来源会话截短 8 位（与会话页头惯例一致）+ 频道名 + 到达时刻，
 * 点击主体切换 preview 展开/收起（aria-expanded 可访问性语义）。 */
export function BoardNoticeBar(props: BoardNoticeBarProps) {
  const { notice } = props;
  const [open, setOpen] = useState(false);
  // ISO 8601 → 本地时刻展示（仅时间部分；jsdom 下 toLocaleTimeString 可用）
  const time = new Date(notice.arrivedAt).toLocaleTimeString();
  return (
    <div
      className="border-b border-[var(--border)] bg-[var(--doing-dim)] px-4 py-1.5 text-sm text-[var(--doing)]"
      data-testid="board-notice-bar"
    >
      <div className="flex items-center gap-2">
        <button
          type="button"
          aria-expanded={open}
          className="flex flex-1 items-center gap-2 text-left"
          onClick={() => setOpen((v) => !v)}
        >
          <span data-testid="board-notice-text">
            收到来自会话 {notice.fromSession.slice(0, 8)} 的板消息（频道 {notice.channel}，{' '}
            {time}）
          </span>
          <span aria-hidden="true">{open ? '▲' : '▼'}</span>
        </button>
        <button
          type="button"
          aria-label="关闭板通知"
          className="rounded px-1 text-[var(--muted-light)] hover:text-[var(--text)]"
          onClick={props.onDismiss}
        >
          ×
        </button>
      </div>
      {/* preview 为服务端 clip_preview 截断摘要（≤1024B），仅展开时可见 */}
      {open ? (
        <p
          className="mt-1 whitespace-pre-wrap text-xs text-[var(--muted-light)]"
          data-testid="board-notice-preview"
          role="note"
        >
          {notice.preview}
        </p>
      ) : null}
    </div>
  );
}
