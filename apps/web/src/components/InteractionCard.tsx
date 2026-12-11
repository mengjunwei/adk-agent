import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import type { InteractionItem } from '@/utils/interaction';
import {
  ASK_DECLINED_ANSWER,
  askSubmitReady,
  composeAskAnswer,
  parseAskQuestions,
} from '@/utils/askCard';
import { toolTitle, parseToolArgs } from '@/utils/toolDisplay';
import { ToolIcon } from '@/utils/toolIcon';

/** ask_user 待审批项的 tool 名判定键（与 builtin-tools ask_user 工具名同源——SSE
 * approval_requested.tool 与等待表 tool 字段均携带该名）。 */
export const ASK_USER_TOOL = 'ask_user';

/** ask 问题文本派生（多问队列顺序渲染——每问一行带序号；单问原样不挂序号）。
 * 无有效问题返回空串（调用方落兜底文案）。 */
function askQuestionsText(args: Record<string, unknown> | null): string {
  const qs = parseAskQuestions(args);
  if (!qs.length) return '';
  return qs.map((q, i) => (qs.length > 1 ? `${i + 1}. ${q.question}` : q.question)).join('\n');
}

/**
 * ask 表单草稿（模块级 Map 按 callId 记忆——跨组件实例存活）：
 * 消息列表虚拟化（overscan 10）会把滚离渲染窗口的 pending ask 卡卸载、滚回时
 * 重挂为新实例——组件内 useState 归零、实例 ref 失忆，靠它们两件事都会坏：
 * - 输入丢失：补充说明/已选 radio 随重挂清空（提问待答期滚去看一眼历史即丢稿）；
 * - 滚动重播：「滚入视口同 callId 只滚一次」的守卫失效——反复被平滑拉回卡中心，
 *   劫持用户浏览。
 * 草稿条目承载三件事：pick（选项序号）/ note（补充说明）/ scrolled（已滚过标记，
 * 滚入视口只对首见 callId 触发一次）。卡离开 pending（提交/拒绝落定、失联）即删
 * 条目——已完成提问不复活旧输入。
 */
interface AskDraft {
  pick: number | null;
  note: string;
  scrolled: boolean;
}

const askDrafts = new Map<string, AskDraft>();

/** 清空 ask 草稿记忆（生产入口：ChatPage 会话切换/卸载时调用——评审 M-2 收口
 * Map 增长，pending 期卸载且永不落定的条目随会话切换清空；测试隔离同用此口——
 * 模块级状态跨用例残留会互相污染）。 */
export function resetAskInteractionMemo(): void {
  askDrafts.clear();
}

/** preview 友好化（流程测试用户反馈：原始 JSON 串直显 `{"question":""}` 不可读）。
 * 契约：preview 是工具入参的 JSON 串（桥登记面）——按已知键提取语义行；ask_user
 * 走双键提取（`{"questions": "[{question:...}]"}` JSON 串数组多问顺序渲染 /
 * `{"question":""}` 直挂——真机 01a24dcf 行 13/19 两形态并存）；解析失败原样透传
 * （plain text 契约兼容）；未知对象键格式化缩进（多行可读）。 */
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
    return askQuestionsText(o) || '（模型未附带问题文本——可直接输入你的指示）';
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

/** 问号圆（ask 问题行前缀图标，13px stroke 线性 + 主题色——提问语义，警示三角
 * 只留给审批 hint；对齐参照实现 ask-question-title 的 HelpCircle 形态）。 */
function HelpCircle() {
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
      className="mt-0.5 shrink-0 text-[var(--accent)]"
    >
      <circle cx="12" cy="12" r="10" />
      <path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3" />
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

/** 键盘图标（审批/提问键盘导航提示行前缀，13px stroke 线性——对齐参照实现
 * keyboardHint 行 KeyboardIcon size-4 形态）。 */
function KeyboardIcon() {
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
      <rect width="20" height="16" x="2" y="4" rx="2" />
      <path d="M6 8h.01" />
      <path d="M10 8h.01" />
      <path d="M14 8h.01" />
      <path d="M18 8h.01" />
      <path d="M6 12h.01" />
      <path d="M10 12h.01" />
      <path d="M14 12h.01" />
      <path d="M18 12h.01" />
      <path d="M8 16h8" />
    </svg>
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
  /** 决策回调（exec pending 态渲染按钮组时挂）：allow 方向。remember 携带
   * 「总是允许」粒度选择（后端联动批 1：tokens 前缀单选 + scope 两档——
   * 结构化路径走 rememberTokens/rememberScope 契约；undefined = 不记）。 */
  onDecision?(allow: boolean, remember?: RememberRequest): void;
  /** 变更集批量决策（scope=invocation——同轮全部未决一并回填）：多张待批卡时
   *  ChatPage 提供，卡片渲染「本轮全批/本轮全拒」 */
  onBatchDecision?(allow: boolean): void;
  /** ask_user 回答回调（pending ask 态渲染表单时挂）：返回 Promise 供组件感知
   * 提交结果——reject 时回退可编辑态并提示（4101 幂等回执已在调用方按成功落定，
   * 不走到本回调的 reject）。opts.declined=拒绝回答方向（固定文案走 ask-answer
   * 通道，调用方按 denied 落定灰显）。 */
  onAnswer?(answer: string, opts?: { declined?: boolean }): Promise<void>;
}

/** 「总是允许」粒度请求（后端联动批 1 契约面）：tokens = 选中的建议前缀（词级），
 * scope = 作用域两档（user=长期所有会话 / session=仅本会话）。 */
export interface RememberRequest {
  tokens: string[];
  scope: 'user' | 'session';
}

/**
 * 交互生命周期卡（一次 ask_user 提问 / shell 审批调用的单卡全生命周期——
 * 同一调用只落一张卡）：
 * - pending 交互态：ask=结构化提问表单（问题标题/正文多问顺序 + 选项 radio 单选
 *   name 按 callId 防跨卡互斥 + 恒有补充说明框 + 拒绝回答；淡蓝底）；exec=审批 hint + $ 命令段 + 记住勾选 + 拒绝/允许按钮组（原
 *   ApprovalCard 形态，淡黄底）——role=alert 保留可及性语义；
 * - settled 摘要态：ask=「提问 → 回答」双段卡（回答文本结构性取得时回显，无文本
 *   落"已回答"）；exec=命令单行 + 已允许/已拒绝药丸（结果摘要/拒绝原因随附）；
 * - held 孤儿等待态：中性"等待用户回答"（挂起证据在、等待表无——渲染层标注后
 *   升级 pending 交互态）；
 * - unknown 审批行孤儿态：灰色"审批已处理"（原灰条语义，仅审批行证据时出现）。
 */
export function InteractionCard(props: InteractionCardProps) {
  const { item } = props;
  // 「总是允许」面板态（后端联动批 1：checkbox 升级为展开面板——cortex 对齐）：
  // 面板展开时 tokens 前缀单选（建议档缺省选首项）+ 作用域 radio（缺省长期）
  const [rememberOpen, setRememberOpen] = useState(false);
  const [rememberPickRaw, setRememberPick] = useState<number | null>(null);
  const [rememberScope, setRememberScope] = useState<'user' | 'session'>('user');
  // 建议档（offered-only：后端下发优先，恢复/回放链前端现算兜底已在上游装配）
  const suggestions = item.suggestions ?? [];
  // 面板缺省选中首条建议（参照实现 rememberPick 同款）——渲染期派生而非 effect
  // 置位（effect 同步 setState 违规）：显式选择前 effectivePick 恒取首档，选中
  // 后以用户选择为准
  const effectivePick =
    rememberPickRaw === null && suggestions.length > 0 ? 0 : rememberPickRaw;
  // 粒度请求组装（允许+记住路径）：未展开/无选择 = undefined 不记
  const rememberRequest = (): RememberRequest | undefined => {
    if (!rememberOpen) return undefined;
    const picked = effectivePick !== null ? (suggestions[effectivePick] ?? null) : null;
    if (!picked) return undefined;
    return { tokens: picked.tokens, scope: rememberScope };
  };
  // ask 模式状态：受控输入（补充说明）+ 选项单选序号 + 提交在途置灰 + 失败回退
  // 提示 + 锁卡（提交/拒绝点击即锁——settled 未落期间防表单重挂重入）；
  // hooks 全部顶部无条件调用——ask 与其余相位只在 JSX 渲染
  // 层分流，hook 顺序保持稳定
  const [answerBusy, setAnswerBusy] = useState(false);
  const [answerError, setAnswerError] = useState<string | null>(null);
  // ask 模式受控输入从模块级草稿初始化（重挂恢复——虚拟化卸载不清稿）；写回见
  // updatePick/updateNote
  const [pick, setPick] = useState<number | null>(() => askDrafts.get(item.callId)?.pick ?? null);
  const [note, setNote] = useState<string>(() => askDrafts.get(item.callId)?.note ?? '');
  const [locked, setLocked] = useState(false);
  // 输入写回草稿 Map（setState 只存活于本实例——跨重挂恢复靠模块级条目；条目在
  // 首见 effect 登记，缺位时防御式补建且不碰 scrolled 标记）
  const updatePick = (v: number | null) => {
    setPick(v);
    const draft = askDrafts.get(item.callId);
    if (draft) draft.pick = v;
    else askDrafts.set(item.callId, { pick: v, note: '', scrolled: false });
  };
  const updateNote = (v: string) => {
    setNote(v);
    const draft = askDrafts.get(item.callId);
    if (draft) draft.note = v;
    else askDrafts.set(item.callId, { pick: null, note: v, scrolled: false });
  };
  // ask 表单容器 ref（滚入视口锚——含问题+选项+输入的整段卡体）
  const askBodyRef = useRef<HTMLDivElement | null>(null);
  const failAsk = () => {
    setAnswerBusy(false);
    setLocked(false);
    setAnswerError('提交失败，请重试');
  };
  const sendAnswer = (text: string, opts?: { declined?: boolean }) => {
    if (!props.onAnswer || answerBusy || locked) return;
    setLocked(true);
    setAnswerBusy(true);
    setAnswerError(null);
    props
      .onAnswer(text, opts)
      .then(() => {
        // 成功后调用方随即乐观落定（interaction_settled）；置灰兜底防卸载前重入
        setAnswerBusy(false);
      })
      .catch(failAsk);
  };
  // ask 结构化解析（纯函数，每次渲染重算——args 小串开销可忽略）：回放行 args 带
  // 完整 questions JSON 可得选项/标题/自由文本位；实时 preview 单问形态回落纯文本
  // 表单（解析层已兼容，不把结构化渲染当必经路径）
  const askQuestions = item.type === 'ask' ? parseAskQuestions(parseToolArgs(item.args)) : [];
  const askQ = askQuestions[0] ?? null;
  const askOptions = askQ?.options ?? [];
  const askFree = askQ?.allowFreeText ?? true;
  // 提交组装（utils/askCard 组合规则）：选项+补充说明 → 「label；说明」单串；
  // 两者皆空 null——按钮 disabled 前置拦截（与后端空白 4101 拒收口径对称）
  const submitAsk = () => {
    const selected = pick !== null ? (askOptions[pick] ?? null) : null;
    const text = composeAskAnswer(selected, note);
    if (text !== null) sendAnswer(text);
  };
  // 拒绝回答：固定文案走既有 /api/ask-answer 链（后端 approve 通道注入模型语义）
  const declineAsk = () => sendAnswer(ASK_DECLINED_ANSWER, { declined: true });

  // ── 键盘导航（对齐参照实现 Z7：数字键直选 + Enter 确认 + 方向键移焦 + 底部
  // 提示行常驻）──
  // exec 审批卡：数字 1=拒绝 / 2=允许执行（直选即提交，对齐数字键直选语义）；
  // Enter=确认允许（常见路径——两钮的默认确认向）；方向键在两钮间移焦（焦点环
  // 由原生 focus 承载）；IME 组合期不响应。表单控件（radio/textarea/按钮）聚焦
  // 时键事件交还原生语义（数字直选/Enter 提交只在卡体焦点下生效——按钮聚焦时
  // Enter 本就触发该按钮，劫持会双发）
  const denyBtnRef = useRef<HTMLButtonElement | null>(null);
  const allowBtnRef = useRef<HTMLButtonElement | null>(null);
  const onExecKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing) return;
    const target = e.target as HTMLElement;
    const inFormControl =
      target instanceof HTMLInputElement ||
      target instanceof HTMLTextAreaElement ||
      target instanceof HTMLButtonElement;
    if (inFormControl) return;
    const decision = (allow: boolean) => {
      e.preventDefault();
      if (!props.busy) props.onDecision?.(allow, allow ? rememberRequest() : undefined);
    };
    switch (e.key) {
      case '1':
        decision(false);
        break;
      case '2':
        decision(true);
        break;
      case 'Enter':
        decision(true);
        break;
      case 'ArrowLeft':
      case 'ArrowUp':
        e.preventDefault();
        denyBtnRef.current?.focus();
        break;
      case 'ArrowRight':
      case 'ArrowDown':
        e.preventDefault();
        allowBtnRef.current?.focus();
        break;
      default:
        break;
    }
  };
  // ask 提问卡：数字 1..n 直选选项（radio 单选置位，不提交——回答可继续补充说明）；
  // Enter=提交回答（submitAsk 内置空白拦截）；textarea 聚焦（输入回答中）不劫持
  const onAskKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing) return;
    const target = e.target as HTMLElement;
    if (
      target instanceof HTMLTextAreaElement ||
      target instanceof HTMLInputElement ||
      target instanceof HTMLButtonElement
    ) {
      return;
    }
    const n = Number(e.key);
    if (Number.isInteger(n) && n >= 1 && n <= askOptions.length) {
      e.preventDefault();
      updatePick(n - 1);
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      if (!props.busy && !answerBusy && !locked) submitAsk();
    }
  };
  // 新提问挂上卡（callId 首见）：滚入视口——提问事件可能在卡落地后才挂上（回放
  // 先行/等待表恢复），或用户已滚到别处；不滚一下就是「模型在等回答，用户却在看
  // 别处」的静默卡死（等 30 分钟超时）。首见登记草稿（空输入）+ 标记已滚——重挂
  // 见 scrolled 即不重播（虚拟化 overscan 卸载重挂的滚动劫持终结）；锁卡期与失败
  // 回退解锁重跑同样命中 scrolled（重试保留原输入）。block:center：整张表单（问题
  // +选项+输入）落视口中间而非只露顶边；jsdom 无布局，测试 stub 断言调用
  const askPending = item.phase === 'pending' && item.type === 'ask';
  useEffect(() => {
    if (!askPending || locked) return;
    const draft = askDrafts.get(item.callId);
    if (draft?.scrolled) return;
    askDrafts.set(
      item.callId,
      draft ? { ...draft, scrolled: true } : { pick, note, scrolled: true },
    );
    askBodyRef.current?.scrollIntoView?.({ block: 'center', behavior: 'smooth' });
  }, [askPending, item.callId, locked, pick, note]);
  // 落定清理：卡离开 pending（提交/拒绝成功落 settled、失联转 held/unknown）删
  // 草稿——已完成提问再挂不复活旧输入
  useEffect(() => {
    if (item.phase !== 'pending') askDrafts.delete(item.callId);
  }, [item.phase, item.callId]);

  // 展示 prompt 兜底链（ask：结构化多问顺序文本 → 单问字段 → preview 友好化 → 占位；
  // item.question 只存首问——多问队列全量以 args 结构化解析为准）
  const promptText =
    item.type === 'ask'
      ? askQuestionsText(parseToolArgs(item.args)) ||
        item.question ||
        formatPreview(item.tool, item.args ?? '') ||
        '（模型未附带问题文本）'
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
          className="group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--accent)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)] outline-none"
          data-testid="interaction-card"
          data-phase="pending"
          data-type="ask"
          tabIndex={0}
          onKeyDown={onAskKeyDown}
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
            ref={askBodyRef}
            className="flex flex-col gap-2 border-t border-[var(--border)] bg-[rgba(59,130,246,0.06)] px-[14px] py-[10px]"
            role="alert"
          >
            {/* 问题正文：结构化多问顺序渲染（header 粗体行 + 正文；多问带序号——
                一次调用多问队列的顺序呈现）；无结构化数据回落 promptText（含
                formatPreview 多问顺序化与占位兜底） */}
            {askQuestions.length ? (
              askQuestions.map((q, qi) => (
                <div key={qi} className={qi > 0 ? 'mt-1' : undefined}>
                  {q.header ? (
                    <div className="mb-0.5 text-xs font-bold text-[var(--accent-secondary)]">
                      {q.header}
                    </div>
                  ) : null}
                  <div className="flex items-start gap-1.5 text-[13px] font-semibold leading-[1.5] text-[var(--text)]">
                    <HelpCircle />
                    <span className="whitespace-pre-wrap">
                      {askQuestions.length > 1 ? `${qi + 1}. ${q.question}` : q.question}
                    </span>
                  </div>
                </div>
              ))
            ) : (
              <div className="flex items-start gap-1.5 text-[13px] font-semibold leading-[1.5] text-[var(--text)]">
                <HelpCircle />
                <span className="whitespace-pre-wrap">{promptText}</span>
              </div>
            )}
            {locked ? (
              // 锁卡态（提交/拒绝已点击、settled 未落）：表单摘除防重挂重入
              // 占位文案与药丸共同承载在途感
              <p className="text-xs text-[var(--muted)]" data-testid="ask-locked">
                已提交，等待模型继续…
              </p>
            ) : (
              <>
                {/* 选项 radio 单选（name 按 callId 区分防跨卡互斥）；
                    label+description 双行 */}
                {askOptions.length ? (
                  <div className="flex flex-col gap-1" role="radiogroup" aria-label="问题选项">
                    {askOptions.map((opt, oi) => (
                      <label
                        key={oi}
                        className={`flex cursor-pointer items-start gap-2 rounded-[var(--radius-sm)] border px-2.5 py-1.5 text-xs leading-[1.5] transition-colors duration-150 ${
                          pick === oi
                            ? 'border-[var(--accent)] bg-[rgba(59,130,246,0.1)] font-semibold'
                            : 'border-[var(--border)] hover:border-[var(--accent)]'
                        }`}
                      >
                        <input
                          type="radio"
                          name={`ask-${item.callId}`}
                          // 自绘圆点（.ask-radio）：原生 radio 选中圈与选中行高亮框
                          // 并存构成"双框"观感（用户实测差评）——圆点指示器弱化后
                          // 行框是唯一强调源
                          className="ask-radio mt-1 shrink-0"
                          checked={pick === oi}
                          disabled={props.busy || answerBusy}
                          onChange={() => updatePick(oi)}
                        />
                        <span className="min-w-0">
                          <span className="block break-words text-[var(--text)]">{opt.label}</span>
                          {opt.description ? (
                            <small className="mt-0.5 block break-words font-normal text-[var(--muted)]">
                              {opt.description}
                            </small>
                          ) : null}
                        </span>
                      </label>
                    ))}
                  </div>
                ) : null}
                {/* 恒有补充说明框：placeholder 按 allow_free_text 分
                    双文案——无选项卡（实时 preview 形态）语境去「所选选项」措辞 */}
                <textarea
                  aria-label="回答输入框"
                  rows={2}
                  value={note}
                  placeholder={
                    !askFree
                      ? '补充说明（可选，填写则优先于所选选项）…'
                      : askOptions.length
                        ? '输入你的回答（优先于所选选项）…'
                        : '输入你的回答…'
                  }
                  disabled={props.busy || answerBusy}
                  onChange={(e) => updateNote(e.target.value)}
                  className="min-h-[40px] w-full resize-y rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs text-[var(--text)] outline-none focus:border-[var(--accent)] disabled:opacity-50"
                />
                {/* 提交中/成功落定前置灰防重复提交；两者皆空禁用（选了选项或写了
                    补充说明才可提交——对齐后端空白拒收口径）。行左端常驻键盘提示
                    （数字直选 + Enter 提交——Z7 提示行形态） */}
                <div className="flex items-center justify-end gap-2">
                  <p
                    className="mr-auto flex items-center gap-1.5 text-[11px] text-[var(--muted)]"
                    data-testid="kbd-hint"
                  >
                    <KeyboardIcon />
                    {askOptions.length
                      ? `数字键 1-${askOptions.length} 选选项 · Enter 提交回答`
                      : 'Enter 提交回答'}
                  </p>
                  <button
                    type="button"
                    className="apv-btn deny"
                    disabled={props.busy || answerBusy}
                    onClick={declineAsk}
                  >
                    拒绝回答
                  </button>
                  <button
                    type="button"
                    className="apv-btn allow"
                    disabled={
                      props.busy ||
                      answerBusy ||
                      !askSubmitReady(pick !== null ? (askOptions[pick] ?? null) : null, note)
                    }
                    onClick={submitAsk}
                  >
                    提交回答
                  </button>
                </div>
                {answerError ? <p className="text-xs text-[var(--error)]">{answerError}</p> : null}
              </>
            )}
          </div>
        </div>
      );
    }
    const cmd = item.command || commandOf(item.args ?? '');
    return (
      <div
        className="group/ta my-1.5 max-w-[88%] overflow-hidden rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--doing)] bg-[var(--tool-bg)] text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)] outline-none"
        data-testid="interaction-card"
        data-phase="pending"
        data-type="exec"
        tabIndex={0}
        onKeyDown={onExecKeyDown}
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
          {/* 「总是允许」ghost 钮（后端联动批 1：cortex 对齐面板——有建议档才
              渲染，offered-only：词法失格/denylist/非 shell 命令不可安全记忆，
              无入口 + 无面板；caret 指示展开） */}
          {suggestions.length > 0 ? (
            <button
              type="button"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-dashed border-[rgba(16,185,129,0.45)] px-2.5 py-1 text-xs text-[var(--done)] transition-colors hover:bg-[rgba(16,185,129,0.1)] disabled:opacity-50"
              data-testid="remember-toggle"
              aria-expanded={rememberOpen}
              disabled={props.busy}
              onClick={() => setRememberOpen((v) => !v)}
            >
              总是允许 <span className="ml-0.5 inline-block text-[10px] transition-transform" style={{ transform: rememberOpen ? 'rotate(180deg)' : 'none' }}>▾</span>
            </button>
          ) : null}
          {/* 按钮 + 键盘提示行（Z7：底部常驻提示 + 确认钮同行形态——提示在左、
              按钮组在右） */}
          <div className="flex basis-full items-center justify-between gap-2 px-1">
            <p
              className="flex items-center gap-1.5 text-[11px] text-[var(--muted)]"
              data-testid="kbd-hint"
            >
              <KeyboardIcon />
              数字键 1 拒绝 · 2 允许执行 · Enter 确认允许
            </p>
            <div className="ml-auto flex gap-2">
              {props.onBatchDecision ? (
                <>
                  <button
                    type="button"
                    className="cursor-pointer rounded-[var(--radius-sm)] border border-dashed border-[var(--border)] px-2 py-1 text-xs text-[var(--muted)] transition-colors hover:bg-[var(--tool-inset-bg)] disabled:opacity-50"
                    data-testid="batch-deny"
                    disabled={props.busy}
                    onClick={() => props.onBatchDecision?.(false)}
                  >
                    本轮全拒
                  </button>
                  <button
                    type="button"
                    className="cursor-pointer rounded-[var(--radius-sm)] border border-dashed border-[rgba(16,185,129,0.45)] px-2 py-1 text-xs text-[var(--done)] transition-colors hover:bg-[rgba(16,185,129,0.1)] disabled:opacity-50"
                    data-testid="batch-allow"
                    disabled={props.busy}
                    onClick={() => props.onBatchDecision?.(true)}
                  >
                    本轮全批
                  </button>
                </>
              ) : null}
              <button
                type="button"
                ref={denyBtnRef}
                className="apv-btn deny"
                disabled={props.busy}
                onClick={() => props.onDecision?.(false)}
              >
                拒绝
              </button>
              <button
                type="button"
                ref={allowBtnRef}
                className="apv-btn allow"
                disabled={props.busy}
                onClick={() => props.onDecision?.(true, rememberRequest())}
              >
                允许执行
              </button>
            </div>
          </div>
          {/* 记住规则粒度面板（后端联动批 1，cortex 对齐展开态）：tokens 前缀
              单选（offered-only 建议档 + runs_scripts 警示行）+ 作用域两档
              （user=长期所有会话 / session=仅本会话）。「允许执行」直点不展开
              = 不记（本次放行）；「记住」走允许按钮同链路的粒度请求 */}
          {rememberOpen && suggestions.length > 0 ? (
            <div
              className="flex basis-full flex-col gap-2 rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--tool-inset-bg)] px-2.5 py-2 text-[11px] leading-relaxed text-[var(--muted)]"
              data-testid="remember-panel"
            >
              <p className="font-semibold text-[var(--text-h)]">以后自动放行这类命令</p>
              <div className="flex flex-col gap-1.5" role="radiogroup" aria-label="放行前缀选择">
                {suggestions.map((sug, si) => (
                  <label
                    key={si}
                    className={`flex cursor-pointer items-start gap-2 rounded-[var(--radius-sm)] border px-2.5 py-1.5 transition-colors ${
                      effectivePick === si
                        ? 'border-[rgba(16,185,129,0.55)] bg-[rgba(16,185,129,0.07)]'
                        : 'border-[var(--border)] hover:border-[rgba(16,185,129,0.35)]'
                    }`}
                  >
                    <input
                      type="radio"
                      name={`rp-${item.callId}`}
                      className="mt-0.5 shrink-0 accent-[var(--done)]"
                      checked={effectivePick === si}
                      onChange={() => setRememberPick(si)}
                    />
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <span className="break-all text-[var(--text)]">
                        <code className="rounded bg-[var(--bg)] px-1 font-mono">{sug.tokens.join(' ')}</code> 开头的命令
                      </span>
                      {sug.runsScripts ? (
                        <span className="text-[var(--doing)]">会执行项目脚本，脚本内容变化不在规则覆盖内</span>
                      ) : null}
                    </span>
                  </label>
                ))}
              </div>
              <div className="flex gap-1.5" role="radiogroup" aria-label="规则作用域">
                <label
                  className={`flex flex-1 cursor-pointer items-center gap-1.5 rounded-[var(--radius-sm)] border px-2 py-1.5 transition-colors ${
                    rememberScope === 'user'
                      ? 'border-[rgba(16,185,129,0.55)] bg-[rgba(16,185,129,0.07)]'
                      : 'border-[var(--border)]'
                  }`}
                >
                  <input
                    type="radio"
                    name={`rs-${item.callId}`}
                    className="accent-[var(--done)]"
                    checked={rememberScope === 'user'}
                    onChange={() => setRememberScope('user')}
                  />
                  长期有效（所有会话）
                </label>
                <label
                  className={`flex flex-1 cursor-pointer items-center gap-1.5 rounded-[var(--radius-sm)] border px-2 py-1.5 transition-colors ${
                    rememberScope === 'session'
                      ? 'border-[rgba(16,185,129,0.55)] bg-[rgba(16,185,129,0.07)]'
                      : 'border-[var(--border)]'
                  }`}
                >
                  <input
                    type="radio"
                    name={`rs-${item.callId}`}
                    className="accent-[var(--done)]"
                    checked={rememberScope === 'session'}
                    onChange={() => setRememberScope('session')}
                  />
                  仅本会话
                </label>
              </div>
            </div>
          ) : null}
        </div>
      </div>
    );
  }

  // ── 终态/等待态：摘要卡（头部状态药丸 + 有信息量的体段）──
  const pill =
    item.phase === 'held'
      ? {
          // held 文案分流：孤儿挂起按交互形态分语义——ask=等用户回答 /
          // exec=等审批（原 ask 专用措辞不再套 shell 场景）
          text: item.type === 'ask' ? '等待用户回答' : '等待审批',
          tone: 'muted' as const,
        }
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
  // {answer,question} 回显 JSON，与双段正文同文两显（结果段省略）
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
      {/* ask settled/held/unknown：问题段（多问队列顺序文本；settled 追加回答段——
          提交后答案回显 / 拒绝灰显「已拒绝回答」——摘要态同口径） */}
      {showAskBody ? (
        <div className="space-y-2.5 border-t border-[var(--border)] px-3.5 py-2.5">
          <div>
            <SectionLabel text="提问" />
            <p
              className={`whitespace-pre-wrap break-words text-[13px] leading-relaxed ${
                item.decision === 'denied' ? 'text-[var(--muted)]' : 'text-[var(--text)]'
              }`}
            >
              {promptText}
            </p>
          </div>
          {item.phase === 'settled' ? (
            <div>
              <SectionLabel text={item.decision === 'denied' ? '未回答' : '回答'} />
              <p
                className={`whitespace-pre-wrap break-words text-[13px] leading-relaxed ${
                  item.decision === 'denied' || !item.answer
                    ? 'text-[var(--muted)]'
                    : 'text-[var(--text-h)]'
                }`}
                data-testid="interaction-answer"
              >
                {item.decision === 'denied' ? '已拒绝回答' : item.answer || '已回答'}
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
