import { useContext, type ReactNode } from 'react';
import type { SubagentSnapshot } from '@/api/types';
import type { ToolCallItem } from '@/state/chat';
import { RollingText } from '@/components/RollingText';
import {
  SubagentNamesContext,
  agentColorOf,
  childLiveAction,
  childStatusLabel,
  isChildActive,
  launchedSubagentIdOf,
  responseNameOf,
  responseStatusOf,
  taskTitleOf,
} from '@/utils/subagentRows';
import { parseToolArgs } from '@/utils/toolDisplay';

/**
 * 子智能体启动行（对齐参照实现 Ggn agentToolCall 行）：时间线里的独立行，
 * 形态 = `头像 + 名称（子代理色）+ 任务标题`，点击在右侧分屏打开子会话。
 * - 启动调用在途：标题照显、不出状态标签；实时流在途调用不带参数，任务要等
 *   回执——此时标题位先出「正在启动」；
 * - 子代理在途且快照带当前工具：标题位**原地切换为子代理当前动作**
 *   （「正在读取 a.md」——参照 Dgn 实时子工具摘要，动作变化竖向滚动）；
 * - 非运行 / 非完成态出状态标签（排队「等待中」/ 失败「执行失败」/ 取消「已停止」
 *   / 需人处理「需要处理」），运行中与已完成不出标签（参照 Ggn showStatusLabel）；
 * - 头像随状态变表情（参照 xG wf-face：等待三点眼 / 运行专注眼 / 完成笑脸 +
 *   对勾角标 / 失败哭脸 + 感叹角标 / 取消方块角标——此处取静态形态）。
 */
type FaceState = 'waiting' | 'running' | 'done' | 'failed' | 'stopped';

/** 子智能体头像（参照 xG 的几何：20×20 圆角方块 + 眼形 + 结果角标；静态形态）。 */
function AgentFace(props: { name: string; state: FaceState }) {
  const eye = '#fff';
  const badge =
    props.state === 'done'
      ? { ring: 'var(--done)', mark: 'check' }
      : props.state === 'failed'
        ? { ring: 'var(--error)', mark: 'alert' }
        : props.state === 'stopped'
          ? { ring: 'var(--muted)', mark: 'stop' }
          : null;
  let eyes: ReactNode;
  switch (props.state) {
    case 'waiting':
      eyes = [5, 10, 15].map((cx) => <circle key={cx} cx={cx} cy={10} r={1.5} />);
      break;
    case 'running':
      eyes = (
        <>
          <path transform="translate(7 0)" d="M0 6 L4 8 V10 A2 2 0 0 1 0 10 Z" />
          <path transform="translate(13 0)" d="M0 8 L4 6 V10 A2 2 0 0 1 0 10 Z" />
        </>
      );
      break;
    case 'failed':
      eyes = (
        <>
          <path transform="translate(7 0)" d="M0 8 L4 6 V10 A2 2 0 0 1 0 10 Z" />
          <path transform="translate(13 0)" d="M0 6 L4 8 V10 A2 2 0 0 1 0 10 Z" />
        </>
      );
      break;
    default:
      eyes = [7, 13].map((x) => (
        <path key={x} transform={`translate(${x} 0)`} d="M0 11 V8 A2 2 0 0 1 4 8 V11 Z" />
      ));
  }
  return (
    <svg
      viewBox="0 0 20 20"
      width={16}
      height={16}
      className="shrink-0 overflow-visible"
      aria-hidden="true"
      data-testid="agent-face"
      data-face-state={props.state}
    >
      <rect x={0} y={0} width={20} height={20} rx={7} fill={agentColorOf(props.name)} />
      <g fill={eye}>{eyes}</g>
      {badge ? (
        <g data-agent-result-badge={props.state}>
          <circle cx={3} cy={17} r={5.5} fill="var(--bg)" />
          <circle cx={3} cy={17} r={5.5} fill={badge.ring} stroke="var(--bg)" strokeWidth={1.5} />
          {badge.mark === 'check' ? (
            <path
              d="m0.5 17 1.7 1.7 3.3-3.4"
              fill="none"
              stroke="#fff"
              strokeWidth={1.5}
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          ) : badge.mark === 'stop' ? (
            <rect x={1} y={15} width={4} height={4} rx={0.5} fill="#fff" />
          ) : (
            <g fill="#fff">
              <rect x={2.25} y={13.7} width={1.5} height={4} rx={0.75} />
              <circle cx={3} cy={19.4} r={0.8} />
            </g>
          )}
        </g>
      ) : null}
    </svg>
  );
}

/** 启动参数里的子代理名 / 任务（回放与实时 started 无 args 时缺席——快照兜底）。 */
function launchArg(item: ToolCallItem, key: string): string | null {
  const v = parseToolArgs(item.args)?.[key];
  return typeof v === 'string' && v.trim() ? v.trim() : null;
}

export function AgentRow(props: {
  item: ToolCallItem;
  /** 本段内并入的状态轮询卡（时序）——无快照时的最新状态来源 */
  polls?: ToolCallItem[];
  /** 子代理快照（实时事实源：状态 + 当前工具 + 名称） */
  snapshot?: SubagentSnapshot;
  /** 点击回调（在右侧分屏打开子会话）；缺省行只读不可点 */
  onOpen?: () => void;
}) {
  const { item } = props;
  const names = useContext(SubagentNamesContext);
  const launchId = launchedSubagentIdOf(item);
  const name =
    props.snapshot?.name ??
    launchArg(item, 'name') ??
    responseNameOf(item) ??
    (launchId ? names[launchId] : undefined) ??
    '子智能体';
  const title = taskTitleOf(props.snapshot?.task ?? launchArg(item, 'task'));
  // 子代理状态：快照（实时事实源）→ 并入的最新轮询回执 → 启动回执
  let polled: string | null = null;
  for (let i = (props.polls?.length ?? 0) - 1; i >= 0 && !polled; i--) {
    polled = responseStatusOf(props.polls?.[i] as ToolCallItem);
  }
  const status = props.snapshot?.status ?? polled ?? responseStatusOf(item);
  // 启动调用在途且尚无子代理状态（实时 tool_call_started 不带参数——任务与
  // 状态都要等回执）：参照实现在途调用不出状态标签，标题位先出「正在启动」
  const launching = item.status === 'running' && status === null;
  const launchFailed = item.status === 'failed';
  const active = isChildActive(status);
  // 子代理当前动作（参照 Dgn：运行中主文本位切到子工具实时摘要）
  const liveAction = childLiveAction(props.snapshot);
  const primary = liveAction ?? (title || (launching ? '正在启动' : ''));
  const face: FaceState =
    launchFailed || status === 'failed'
      ? 'failed'
      : status === 'cancelled'
        ? 'stopped'
        : status === 'queued'
          ? 'waiting'
          : status === 'completed'
            ? 'done'
            : 'running';
  const label = launchFailed ? '执行失败' : childStatusLabel(status);
  const clickable = !!props.onOpen;
  return (
    <div
      className="flex w-full min-w-0 flex-col"
      data-testid="agent-row"
      data-tool-name={item.tool}
      data-child-status={status ?? undefined}
      data-child-active={active ? 'true' : undefined}
    >
      <div
        role={clickable ? 'button' : undefined}
        tabIndex={clickable ? 0 : undefined}
        aria-label={clickable ? '在右侧打开' : undefined}
        title={clickable ? '在右侧打开' : undefined}
        data-testid="agent-row-head"
        onClick={clickable ? props.onOpen : undefined}
        onKeyDown={
          clickable
            ? (e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  props.onOpen?.();
                }
              }
            : undefined
        }
        className={`group/agent summary-hover-text inline-flex max-w-full min-w-0 items-center gap-2 self-start text-left text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
          clickable ? 'cursor-pointer' : 'cursor-default'
        }`}
      >
        <AgentFace name={name} state={face} />
        <span
          data-testid="agent-name"
          data-summary-preserve-color=""
          className="inline-flex min-w-0 max-w-36 shrink-0 items-center truncate font-normal leading-[1.5]"
          style={{ color: agentColorOf(name) }}
        >
          {name}
        </span>
        <RollingText contentKey={primary} contentRefreshVersion={primary} enabled>
          <span
            className={`min-w-0 truncate font-normal ${
              liveAction ? 'text-[var(--muted)]' : 'text-[var(--muted-light)]'
            }`}
            data-testid="agent-primary"
            data-live={liveAction ? 'true' : undefined}
          >
            {primary}
          </span>
        </RollingText>
        {label ? (
          <span
            data-testid="agent-status"
            className={`shrink-0 whitespace-nowrap ${
              launchFailed ? 'text-[var(--error)]' : 'text-[var(--muted)]'
            }`}
          >
            {label}
          </span>
        ) : null}
      </div>
    </div>
  );
}
