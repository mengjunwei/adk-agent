import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ClipboardEvent,
  type ReactNode,
} from 'react';
import type { UploadAck } from '@/api/types';
import type { MessageAttachment } from '@/state/chat';
import { formatSize } from '@/utils/attachments';
import {
  APPROVAL_LABELS,
  APPROVAL_QUICK_TIERS,
  THINKING_LABELS,
  THINKING_LEVELS,
} from '@/utils/sessionSettings';
import { UsageIndicator, type UsageBreakdownItem } from '@/components/UsageBar';
import { StatusCapsuleGroup } from '@/components/StatusCapsule';
import { ComposerMenu, type ComposerMenuItem } from '@/components/ComposerMenu';
import {
  Icon,
  ICON_ARROW_UP,
  ICON_BRAIN,
  ICON_CHECK,
  ICON_CHEVRON_DOWN,
  ICON_CLOSE,
  ICON_SETTINGS,
  ICON_FILE_CODE,
  ICON_FILE_TEXT,
  ICON_HAND,
  ICON_INFO,
  ICON_PLUS,
  ICON_SQUARE_FILL,
  ICON_TERMINAL,
} from '@/components/icons';

/**
 * 运行中提交去向（三态提交选择——item 331 Q1 改为发送钮旁去向菜单承载，语义面
 * 不变）：injectNow=立即注入当前轮（POST /steer，不打断运行——**默认**，owner
 * 追加拍板）；queue=排队（当前轮终态后 FIFO 自动派发）；nextRound=下一轮优先
 * （可选第三档——入队并移到队首，当前轮终态后第一个发出，优先于已排队消息——
 * Zed Send Now 等价形态）。带附件提交恒注入当前轮（附件是「本轮就要看」的意图
 * 信号——期B B3 裁决，不因选择漂移），三态只对纯文本生效。审批挂起态强制 queue
 * （挂起降噪——canAutoDispatch 挂起期不派发，「注入/下一轮优先」在挂起态不成立）。
 */
export type SteerSubmitPlan = 'queue' | 'injectNow' | 'nextRound';

/** 默认提交去向（item 331 owner 追加拍板「默认注入当前轮」）：injectNow——运行中
 *  回车即 POST /steer 注入进行中轮次（不打断运行）；「排队/下一轮优先」为显式
 *  可选档。 */
const DEFAULT_SUBMIT_PLAN: SteerSubmitPlan = 'injectNow';

/**
 * 三态选项词表（去向菜单项与提交钮文案回显单源）：label=菜单项标题；
 * title=菜单项次级说明（desc）；sendLabel/sendTitle=提交钮可访问名/悬停
 * （queue 保持既有「排队发送」可访问名——旧断言与读屏口径零波及）。
 * 菜单序 = 注入当前轮（默认）→ 排队 → 下一轮优先（可选第三档，label 不用
 * 「立即发」以免误导——注入当前轮才是真正立即）。
 */
const SUBMIT_PLAN_OPTIONS: Array<{
  value: SteerSubmitPlan;
  label: string;
  title: string;
  sendLabel: string;
  sendTitle: string;
}> = [
  {
    value: 'injectNow',
    label: '注入当前轮',
    title: '立即注入当前轮（不打断运行）：steer 注入进行中轮次，不中断当前 run',
    sendLabel: '注入当前轮',
    sendTitle: '立即注入当前轮（不打断运行）——steer 注入进行中轮次，不中断当前 run',
  },
  {
    value: 'queue',
    label: '排队',
    title: '排队发送：当前轮结束后按顺序自动处理',
    sendLabel: '排队发送',
    sendTitle: '加入队列（当前轮结束后自动处理）',
  },
  {
    value: 'nextRound',
    label: '下一轮优先',
    title: '下一轮优先：移到队首，当前轮结束后第一个发送（优先于已排队消息）',
    sendLabel: '下一轮优先直发',
    sendTitle: '下一轮优先：移到队首，当前轮结束后第一个发送（优先于已排队消息）',
  },
];

export interface ComposerProps {
  running: boolean;
  disabled?: boolean;
  /** 发送：attachments 为已上传附件元数据（无附件时以单参调用，兼容纯文本形态） */
  onSend(text: string, attachments?: MessageAttachment[]): void;
  /** 运行中补注（期B B3 steer 多模态 + 三态提交选择）：带附件时 ChatPage 直发
   *  POST /steer（注入当前轮，不打断运行）；纯文本按第三参 plan 分流（缺省
   *  'queue' 排队语义——旧调用形态单参/双参兼容，显式选择才携带第三参）。 */
  onSteer(text: string, attachments?: MessageAttachment[], plan?: SteerSubmitPlan): void;
  onCancel(): void;
  /** 附件上传通道（ChatPage 注入 client.upload）；缺省时附件按钮隐藏 */
  upload?: (file: File) => Promise<UploadAck>;
  /** 附件服务端删除通道（ChatPage 注入 client.deleteFile）：移除已上传未发送
   *  的 chip 时同步删除服务端行+对象（选文件即上传——纯本地移除留孤儿附件）；
   *  缺省时仅本地移除（旧行为兼容）。 */
  deleteFile?: (id: string) => Promise<void>;
  /** 本地消息队列可见承载：条目在输入区上方按 FIFO 展示、逐条可删，
   *  轮次终态后由队列注册表逐条作为新轮派发（不由 reducer 终态清空） */
  steerQueue?: { id: string; text: string }[];
  /** 队列条目删除（用户点 × 从队列摘除不发送） */
  onRemoveSteer?(id: string): void;
  /** 队列条目编辑（报告 §4-③ 回填式最简形态）：点「编辑」宿主页摘除条目并把
   *  原文经 draftBackfill 回填 composer 草稿——复用 remove+文本透传，零 registry
   *  新方法；改完再提交按当轮运行态自然分流。缺省时编辑钮不渲染 */
  onEditSteer?(id: string): void;
  /** 草稿回填载荷（宿主页→composer 单向通道）：seq 递增触发（dropFiles 同款
   *  seq 判别），effect 消费 setText+聚焦——队列条目编辑回填与「注入当前轮」
   *  失败原文还原共用同一通道。null/缺席=无回填 */
  draftBackfill?: { text: string; seq: number } | null;
  /** 队列条目「注入当前轮（不打断运行）」（显式调 POST /steer，steer 本身不打断 run） */
  onSteerNow?(id: string): void;
  /** 仅确有活跃运行轮时为 true：非运行态隐藏注入入口，防 4101 无活跃轮误触 */
  canSteerNow?: boolean;
  /** 队列是否处于暂停态（用户停止吸收取消/早退暂停）：显示「已暂停」与恢复入口 */
  queuePaused?: boolean;
  onResumeQueue?(): void;
  onClearQueue?(): void;
  /** 审批挂起合成信号（item 331 挂起降噪，ChatPage queueApprovalPending 直传
   *  = pendingApproval ∨ 等待表恢复 ∨ approvalBusy）：去向菜单锁定强制排队、
   *  队列头/占位文案分流（canAutoDispatch 挂起期不派发——「下轮自动处理」在
   *  挂起态是误导）；缺省 false 不分流（旧行为兼容） */
  approvalPending?: boolean;
  /** 上下文容量圆环数据源（ChatPage 透传 state.usage）；null 时圆环隐藏 */
  usage?: { used: number; window: number; breakdown?: UsageBreakdownItem[] } | null;
  /** 附件 vision 门控（审计 P3 #24）：false=当前模型无图片理解能力——图片文件
   *  拒收（文档照常）+ 提示行；粘贴图片拦截（文件字节不走文本通道防乱码）。
   *  缺省 true 不门控（能力未知收走功能是误伤） */
  visionEnabled?: boolean;
  /** 拖拽文件入会话（对齐参照实现 Z2）：宿主页全窗 drop 的文件载荷（seq 递增
   *  触发）——effect 消费后走 pickFiles 既有链路（上传/预览/chips 与「+」同源）；
   *  null/缺席 = 无拖入 */
  dropFiles?: { files: File[]; seq: number } | null;
  /** composer 上沿状态胶囊组插槽（胶囊组重构批）：ChatPage 装配 goal/activity
   *  胶囊传入——StatusCapsuleGroup 容器（互斥单开 context + 并排布局）在
   *  Composer 侧承担，children 为胶囊实例（goal 五回调/判定全在 ChatPage，
   *  Composer 只当布局容器——原 goalIndicator 工具行插槽退役：胶囊组并排位
   *  对齐参照 composer-status-row 形态）；undefined/空不渲染 */
  statusCapsules?: ReactNode;
  /** 会话已有消息（占位文案分流——参照 chat.placeholder：新任务「向 … 提问」、
   *  有历史的后续轮「提出后续修改要求」）；缺省按新任务 */
  hasHistory?: boolean;
  /** 会话配置通道（四档快切批终稿——owner 裁定分工：审批策略走右簇四档快切
   *  （对齐 Claude Code，见下）；思考等级等细设置留「⚙ 会话配置」气泡——气泡
   *  审批段退役，不与四档快切重复）。approvalPolicy=生效值（B 档契约：显式值
   *  优先否则全局默认 ask_when_needed 的 effective 回显，点选仍写显式值）；
   *  两入口同走 onControlChange→PATCH settings 全字段替换（下一轮生效语义）。
   *  缺省隐藏（非会话态不显） */
  sessionControls?: {
    thinkingLevel: string | null;
    approvalPolicy: string | null;
    onControlChange(patch: { thinkingLevel?: string | null; approvalPolicy?: string | null }): void;
  } | null;
  /** 模型快切（W-NEW-14 composer 对齐 zcode 批 + 控件 zcode 化批）：三者齐备才
   *  渲染控件（缺省隐藏——非会话态/无团队归属不显）。label=当前绑定模型
   *  displayName（null=跟随默认模型，触发器占位「默认模型」）；options=团队可用
   *  模型（label=displayName 纯名、desc=供应商名次级说明）；切换经 ChatPage PATCH
   *  会话 settings 全字段替换（SessionSettingsPage 同款保存语义）。控件为富菜单
   *  形态（ComposerMenu 基座），置右簇发送钮左侧（zcode 底栏布局） */
  modelSelector?: {
    /** 当前会话绑定 modelId（null=跟随默认模型） */
    value: string | null;
    label: string | null;
    options: Array<{ value: string; label: string; desc?: string }>;
    onModelChange(modelId: string | null): void;
    /** 团队无可用模型的空态引导（模型选择器常驻批——PM 派单：控件永远在，
     *  zcode 从不隐藏；菜单尾渲染引导项，点击 onGo 跳供应商页）；缺省不渲染 */
    emptyHint?: { text: string; onGo(): void };
  } | null;
}

/** 附件草稿（chips 数据源）：ack=null 为上传在途，failed=true 为上传失败
 * （失败项不阻塞发送，仅成功项随 run 请求携带）。previewUrl 为本地 objectURL
 * （全部文件类型创建——图片当预览缩略图、文档当下载链接随气泡续用；不 revoke，
 * 移除未发送的 chip 才回收；发送后气泡续用同图片口径）。isImage 承载 chips 分流
 * （previewUrl 不再是图片判据——审计 P3 #23 文档胶囊下载链接改造）。 */
interface DraftAttachment {
  key: number;
  file: File;
  ack: UploadAck | null;
  failed: boolean;
  previewUrl?: string;
  isImage: boolean;
}

/** 自动增高（对齐参照实现 Lexical 输入 min-h-10 / max-h-40）：单行 40px，上限
 * 160px（8 行 × 20px）后内部滚动。 */
const TA_MIN_HEIGHT = 40;
const TA_MAX_HEIGHT = 160;

/** 附件数量上限（对齐参照实现 Z9 maxFiles 8）：超限截断 + 提示行。 */
const MAX_ATTACHMENTS = 8;

/** 粘贴超长纯文本阈值（参照实现粘贴插件：≥ 15360 字符的纯文本转文本附件，
 * 不直接灌进输入框）。 */
const LONG_TEXT_PASTE = 15_360;

export function Composer(props: ComposerProps) {
  const [text, setText] = useState('');
  const [drafts, setDrafts] = useState<DraftAttachment[]>([]);
  // 运行中提交去向（三态提交选择，item 331 Q1 去向菜单承载）：选择器改发送钮
  // 旁菜单触发器（默认注入当前轮=owner 追加拍板）；选择跨运行期保持（Zed Steer
  // toggle 同款粘性——触发器常驻可见，当前去向诚实回显，不隐式重置）
  const [submitPlan, setSubmitPlan] = useState<SteerSubmitPlan>(DEFAULT_SUBMIT_PLAN);
  // 附件上限提示（对齐参照实现 Z9 toast 语义——无 toast 体系，框下内联提示行
  // 3 秒自动消退；同批连续触发重置计时）
  const [limitNotice, setLimitNotice] = useState(false);
  const limitTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  // 草稿键序列（ref 持有——组件重渲染不得重置，防多次选文件的 key 冲突）
  const draftSeqRef = useRef(0);
  // 草稿数量镜像（上限计算读数——state 闭包值在同类回调里恒为当批快照，ref 同步
  // 后跨批准确；effect 时点同步，同一事件批次内的连批 pick 极罕见不追）
  const draftCountRef = useRef(0);
  useEffect(() => {
    draftCountRef.current = drafts.length;
  }, [drafts]);

  const uploading = drafts.some((d) => !d.ack && !d.failed);

  // textarea 自动增高：输入时高度自适应内容（min 1 行 / max 8 行封顶内部滚动）。
  // 高度先清零再量 scrollHeight（换行收缩场景需要）；jsdom 无布局 scrollHeight 恒 0 →
  // 回落 min 高度，不影响断言。
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    const h = Math.min(Math.max(el.scrollHeight, TA_MIN_HEIGHT), TA_MAX_HEIGHT);
    el.style.height = `${h}px`;
    el.style.overflowY = el.scrollHeight > TA_MAX_HEIGHT ? 'auto' : 'hidden';
  }, [text]);

  const removeDraft = (key: number) => {
    // 已上传（ack 落定）未发送的草稿：服务端行+对象同步删（fire-and-forget——
    // 失败不阻塞本地移除，服务端残留属上传者本人无权限/泄漏面；在途/失败 chip
    // 无 ack 即无服务端行，不触发）。drafts 读当前渲染闭包（onClick 时点已含
    // 回执态）；不在 setDrafts updater 内调用（updater 须纯，StrictMode 双调会
    // 重复请求）
    const target = drafts.find((d) => d.key === key);
    if (target?.ack && props.deleteFile) {
      void props.deleteFile(target.ack.id).catch(() => {});
    }
    setDrafts((prev) => {
      const t = prev.find((d) => d.key === key);
      if (t?.previewUrl) URL.revokeObjectURL(t.previewUrl);
      return prev.filter((d) => d.key !== key);
    });
  };

  const pickFiles = (files: FileList | File[] | null) => {
    if (!files || !props.upload) return;
    // 数量上限（对齐参照实现 Z9 maxFiles 8）：能放几个放几个，超出截断 + 提示行
    const room = Math.max(0, MAX_ATTACHMENTS - draftCountRef.current);
    const incoming = Array.from(files).slice(0, room);
    if (incoming.length < Array.from(files).length) {
      setLimitNotice(true);
      if (limitTimerRef.current) clearTimeout(limitTimerRef.current);
      limitTimerRef.current = setTimeout(() => setLimitNotice(false), 3000);
    }
    for (const file of incoming) {
      const key = ++draftSeqRef.current;
      const isImage = file.type.toLowerCase().startsWith('image/');
      // vision 门控（审计 P3 #24）：无 VL 模型拒收图片（文档照常上传）；提示行
      // （vision-hint）在场解释图片去向——参照 plus-menu 同款门控语义
      if (isImage && props.visionEnabled === false) continue;
      // 全文件类型建 objectURL（审计 P3 #23）：图片预览 + 文档下载链接（blob URL
      // 指向本地文件原字节——气泡胶囊 <a download> 可取回原文件）
      const previewUrl = URL.createObjectURL(file);
      setDrafts((prev) =>
        prev.concat({ key, file, ack: null, failed: false, previewUrl, isImage }),
      );
      // 上传回执按 key 回填（chip 已被移除则映射落空，自然丢弃）
      props.upload(file).then(
        (ack) => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, ack } : d))),
        () => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, failed: true } : d))),
      );
    }
    // 复位 input 允许重复选择同一文件
    if (fileInputRef.current) fileInputRef.current.value = '';
  };

  // 失败重试（对齐参照实现 Z9 retryUpload）：failed chip 重跑 upload 通道（file
  // 引用在草稿上——原字节仍在）；重试期回 uploading 态，回执/失败按原 key 回填
  const retryDraft = (key: number) => {
    const target = drafts.find((d) => d.key === key);
    if (!target || !props.upload || uploading) return;
    setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, failed: false, ack: null } : d)));
    props.upload(target.file).then(
      (ack) => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, ack } : d))),
      () => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, failed: true } : d))),
    );
  };

  // 拖拽文件注入（对齐参照实现 Z2）：宿主页全窗 drop → seq 递增触发——
  // pickFiles 与「+」/粘贴同链路（vision 门控/上限拦截/chips 全部同一套）
  const dropSeqRef = useRef(0);
  useEffect(() => {
    const payload = props.dropFiles;
    if (!payload || payload.seq === dropSeqRef.current) return;
    dropSeqRef.current = payload.seq;
    pickFiles(payload.files);
    // 仅按 seq 触发：pickFiles 引用不稳定（每次渲染重建）不入依赖
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.dropFiles?.seq]);

  // 草稿回填消费（宿主页→composer 单向通道）：队列条目「编辑」回填与「注入当前
  // 轮」失败原文还原共用——seq 递增触发（dropFiles 同款 seq 装置），applyBackfill
  // 落文本并聚焦（立即续改；替换式回填——草稿区已有文字被覆盖是编辑语义的诚实
  // 形态，拼接会产生畸形合并消息）
  const backfillSeqRef = useRef(0);
  const applyBackfill = (backfillText: string) => {
    setText(backfillText);
    textareaRef.current?.focus();
  };
  useEffect(() => {
    const payload = props.draftBackfill;
    if (!payload || payload.seq === backfillSeqRef.current) return;
    backfillSeqRef.current = payload.seq;
    applyBackfill(payload.text);
    // 仅按 seq 触发：applyBackfill 引用不稳定（每次渲染重建）不入依赖
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.draftBackfill?.seq]);

  // 粘贴（对齐参照实现粘贴插件的判定次序）：
  // ① 剪贴板含文件（截图 Ctrl+V / 复制的图片或文件）且非表格形态 → 拦截为附件
  //    上传，复用「+」按钮同链路（文件内容不走文本粘贴通道——截图 png 会粘出
  //    空串/乱码字符；preventDefault 在确认有文件后才执行）；表格形态（文本含
  //    制表符，或 HTML 是 Excel / <table>）保持默认粘贴为文本；
  // ② 无文件的纯文本 ≥ 15360 字符 → 转文本附件（upload 通道在场时）；
  // ③ 其余默认粘贴。
  // vision 门控（审计 P3 #24）：无 VL 模型粘了也读不了图——图片滤除（与「+」
  // 同款门控），文档照常上传；纯图片粘贴 preventDefault 防字节进 textarea 乱码
  const onPaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const dt = e.clipboardData;
    if (!dt) return;
    const plain = typeof dt.getData === 'function' ? dt.getData('text/plain') : '';
    const html = typeof dt.getData === 'function' ? dt.getData('text/html') : '';
    const spreadsheetLike =
      plain.includes('\t') ||
      /<table[\s>]/i.test(html) ||
      /urn:schemas-microsoft-com:office:excel/i.test(html);
    const items = dt.items;
    const files: File[] = [];
    if (items) {
      for (const item of Array.from(items)) {
        if (item.kind !== 'file') continue;
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (!spreadsheetLike && files.length > 0) {
      if (!props.upload) return;
      const accepted =
        props.visionEnabled === false
          ? files.filter((f) => !f.type.toLowerCase().startsWith('image/'))
          : files;
      e.preventDefault();
      if (accepted.length > 0) pickFiles(accepted);
      return;
    }
    if (props.upload && plain.length >= LONG_TEXT_PASTE) {
      e.preventDefault();
      pickFiles([new File([plain], '粘贴文本.txt', { type: 'text/plain' })]);
    }
  };

  const submit = (mode: 'send' | 'steer') => {
    const ackedDrafts = drafts.filter((d) => d.ack !== null);
    // 纯文本且无附件草稿：不发送（发送钮 disabled 兜底一致）
    if (text.trim().length === 0 && ackedDrafts.length === 0) return;
    if (mode === 'send') {
      // 在途上传未落定：阻断发送（chips 全部落定后 Enter 再生效），防竞态漏带
      if (uploading) return;
      const attachments: MessageAttachment[] = ackedDrafts.map((d) => ({
        id: (d.ack as UploadAck).id,
        name: d.file.name,
        mime: d.file.type,
        size: d.file.size,
        kind: (d.ack as UploadAck).kind,
        url: d.previewUrl,
      }));
      setDrafts([]);
      setText('');
      // 无附件保持单参调用形态（与纯文本 run 请求体逐字段一致）
      if (attachments.length > 0) props.onSend(text.trim(), attachments);
      else props.onSend(text.trim());
    } else {
      // steer 通道（期B B3 多模态 + 三态提交选择）：携带已上传附件走 POST /steer
      // （运行中补图，不打断运行；附件恒注入当前轮——「本轮就要看」的意图信号，
      // 不随提交去向选择漂移）；纯文本按提交去向分流（injectNow=默认——POST
      // /steer 立即注入当前轮；queue=排队 FIFO 追加保持既有单参调用形态兼容；
      // nextRound=入队并置队首下一轮优先直发）。审批挂起强制 queue（
      // canAutoDispatch 挂起期不派发——注入/下一轮优先在挂起态不成立，粘性选择
      // 暂不生效，resolve 后恢复）。草稿随提交清空（与 send 同口径——注入失败时
      // 宿主页经 draftBackfill 通道回填原文，不丢字）
      const attachments: MessageAttachment[] = ackedDrafts.map((d) => ({
        id: (d.ack as UploadAck).id,
        name: d.file.name,
        mime: d.file.type,
        size: d.file.size,
        kind: (d.ack as UploadAck).kind,
        url: d.previewUrl,
      }));
      setDrafts([]);
      setText('');
      const plan: SteerSubmitPlan = props.approvalPending ? 'queue' : submitPlan;
      // 附件恒注入当前轮（期B B3：宿主页 attachments 臂直发 POST /steer 不读
      // plan——保持既有双参调用形态，不随去向选择漂移）；纯文本 queue（显式选
      // 排队/挂起强制）保持既有单参调用形态（旧断言与调用方零波及）；显式去向
      // 才携带第三参
      if (attachments.length > 0) props.onSteer(text.trim(), attachments);
      else if (plan === 'queue') props.onSteer(text.trim());
      else props.onSteer(text.trim(), undefined, plan);
    }
  };

  const onTextarea = useCallback((el: HTMLTextAreaElement | null) => {
    textareaRef.current = el;
  }, []);

  // 占位文案（参照 chat.placeholder 三态 + item 331 审批挂起分流）：审批挂起运行中
  // 「等待审批中——输入将排队，审批结束后自动处理」（挂起降噪——诚实承载强制排队
  // 口径；仅 running 期生效——held 终态 running=false，空闲直发语义照旧不冒充排队）；
  // 任务处理中「输入将注入当前轮」（与默认去向=注入当前轮写准——文案随 owner 追加
  // 拍板更新，实际去向以去向菜单触发器/提交钮回显为准）；空闲时按有无历史分
  // 「向 … 提问」/「提出后续修改要求」（本项目无 @ 上下文与 / 斜杠命令，新任务
  // 文案不带这两段）
  const placeholder = props.running
    ? props.approvalPending
      ? '等待审批中——输入将排队，审批结束后自动处理'
      : '输入将注入当前轮'
    : props.hasHistory
      ? '提出后续修改要求'
      : '向 adk-agent 提问';

  const images = drafts.filter((d) => d.isImage);
  const docs = drafts.filter((d) => !d.isImage);
  const hasAckedDrafts = drafts.some((d) => d.ack !== null);

  // 提交去向派生（item 331 Q1 去向菜单 + 挂起降噪）：effectivePlan=审批挂起强制
  // queue 后的实际去向（提交与提交钮回显同源）；附件草稿在场时 B3 锁定注入当前轮。
  const effectivePlan: SteerSubmitPlan = props.approvalPending ? 'queue' : submitPlan;
  const planOption = SUBMIT_PLAN_OPTIONS.find((o) => o.value === effectivePlan);
  const planLocked = props.approvalPending || hasAckedDrafts;
  // 触发器文案分流：挂起=「排队（审批结束后自动处理）」（§三.4 回显——强制排队
  // 口径在场解释）；附件随本轮=B3 诚实回显（现状仅藏在 title 里）；其余=当前去向
  const planTriggerLabel = props.approvalPending
    ? '排队（审批结束后自动处理）'
    : hasAckedDrafts
      ? '附件随本轮'
      : (planOption?.label ?? '注入当前轮');
  const planTriggerTitle = props.approvalPending
    ? '审批挂起中：提交将排队，审批结束后自动处理'
    : hasAckedDrafts
      ? '附件随本轮注入当前轮（不打断运行）——附件是「本轮就要看」的意图信号（期B B3）'
      : `发送去向：${planOption?.title ?? ''}`;
  // 非默认去向徽标（owner 拍板）：显式选中非默认（排队/下一轮优先）时发送钮旁
  // 小徽标提示——挂起强制 queue 与附件锁定不是「选中」，不出徽标（锁定态由触发
  // 器文案承载）；空闲无去向概念不出
  const showPlanBadge =
    props.running &&
    !props.approvalPending &&
    !hasAckedDrafts &&
    submitPlan !== DEFAULT_SUBMIT_PLAN;

  return (
    /* 输入区外层全宽（左右 16px 与消息列同缘；底 16px——参照 dock 的 pb-4）：
       无分隔线无底色，消息列不滚入其下 */
    <div className="input-area">
      {/* 本地消息队列（FIFO 逐条新轮派发）：运行中回车进本地队列，自然轮末按序自动发送；暂停态显示已暂停+恢复/清空；
          运行中提供「注入当前轮（不打断运行）」显式 steer 入口，编辑钮回填式改稿（摘条目+原文回填输入框），删除钮单条摘除 */}
      {props.steerQueue && props.steerQueue.length > 0 ? (
        <div className="composer-queue" data-testid="steer-queue">
          <div className="composer-queue-count flex items-center justify-between gap-2" data-testid="steer-queue-count">
            <span>
              {props.queuePaused
                ? `待处理 ${props.steerQueue.length} 条（已暂停）`
                : props.approvalPending
                  ? `待处理 ${props.steerQueue.length} 条（审批结束后自动处理）`
                  : `待处理 ${props.steerQueue.length} 条（下轮自动处理）`}
            </span>
            <span className="flex shrink-0 items-center gap-2">
              {props.queuePaused && props.onResumeQueue ? (
                <button
                  type="button"
                  className="cursor-pointer text-[var(--accent-secondary)] underline underline-offset-2"
                  data-testid="steer-queue-resume"
                  onClick={() => props.onResumeQueue?.()}
                >
                  恢复队列
                </button>
              ) : null}
              {props.onClearQueue ? (
                <button
                  type="button"
                  className="cursor-pointer text-[var(--muted)] hover:text-[var(--text)]"
                  data-testid="steer-queue-clear"
                  onClick={() => props.onClearQueue?.()}
                >
                  清空队列
                </button>
              ) : null}
            </span>
          </div>
          {props.steerQueue.map((q) => (
            <div key={q.id} className="composer-queue-item" data-testid="steer-queue-item">
              <span className="composer-queue-text" title={q.text}>
                {q.text}
              </span>
              {/* 编辑（回填式，报告 §4-③）：摘除条目+原文回填输入框（改完再提交，
                  宿主页 remove+draftBackfill 承载——零 registry 新方法最简形态） */}
              {props.onEditSteer ? (
                <button
                  type="button"
                  aria-label={`编辑待处理 ${q.text}`}
                  title="编辑：摘除条目并把原文回填输入框（改完再提交）"
                  className="cursor-pointer rounded border border-[var(--border)] px-1.5 py-0.5 text-[11px] text-[var(--muted)] hover:text-[var(--text)]"
                  data-testid="steer-queue-edit"
                  onClick={() => props.onEditSteer?.(q.id)}
                >
                  编辑
                </button>
              ) : null}
              {props.onSteerNow && props.canSteerNow ? (
                <button
                  type="button"
                  aria-label={`注入当前轮（不打断运行） ${q.text}`}
                  title="注入当前轮（不打断运行）：steer 注入进行中轮次，不中断当前 run"
                  className="cursor-pointer rounded border border-[var(--border)] px-1.5 py-0.5 text-[11px] text-[var(--muted)] hover:text-[var(--text)]"
                  data-testid="steer-queue-insert-now"
                  onClick={() => props.onSteerNow?.(q.id)}
                >
                  注入当前轮（不打断运行）
                </button>
              ) : null}
              <button
                type="button"
                aria-label={`移除待处理 ${q.text}`}
                title="从队列删除（不发送）"
                className="composer-queue-remove"
                data-testid="steer-queue-remove"
                onClick={() => props.onRemoveSteer?.(q.id)}
              >
                <Icon size={12}>{ICON_CLOSE}</Icon>
              </button>
            </div>
          ))}
        </div>
      ) : null}
      {/* composer 上沿状态胶囊组（胶囊组重构批）：goal+activity 并排（组内
          互斥单开）；空组不渲染（无胶囊零占位） */}
      {props.statusCapsules != null ? (
        <StatusCapsuleGroup>{props.statusCapsules}</StatusCapsuleGroup>
      ) : null}

      {/* composer 容器（参照 data-composer-layout=stacked：圆角 16px、0.5px 描边、
          p-3、列向 gap-3——附件区在上、输入居中、工具行在下） */}
      <form
        className="composer"
        data-testid="composer"
        onSubmit={(e) => {
          e.preventDefault();
          submit(props.running ? 'steer' : 'send');
        }}
      >
        {/* 待发送附件区（框内上沿——参照 div.contents > flex-col items-start gap-2）：
            图片 48px 缩略图 + 文档胶囊，同一 testid 壳承载 */}
        {drafts.length > 0 ? (
          <div className="composer-attachments" data-testid="attachment-chips">
            {images.length > 0 ? (
              <div className="flex max-w-full flex-wrap items-center gap-2">
                {images.map((d) => (
                  <div
                    key={d.key}
                    className="pending-img-chip"
                    data-upload-status={
                      d.ack !== null ? 'ready' : d.failed ? 'failed' : 'uploading'
                    }
                  >
                    <img src={d.previewUrl} alt={d.file.name} />
                    {d.ack !== null ? (
                      <span className="pending-chip-ready" title="上传完成">
                        ✓
                      </span>
                    ) : d.failed ? (
                      <span className="pending-chip-overlay" role="alert">
                        <span className="text-[var(--error)]">上传失败</span>
                        <button
                          type="button"
                          aria-label={`重试上传 ${d.file.name}`}
                          data-testid="attachment-retry"
                          className="cursor-pointer text-[var(--error)] underline underline-offset-2"
                          onClick={() => retryDraft(d.key)}
                        >
                          重试
                        </button>
                      </span>
                    ) : (
                      <span className="pending-chip-overlay" role="status">
                        上传中…
                      </span>
                    )}
                    <button
                      type="button"
                      aria-label={`移除附件 ${d.file.name}`}
                      className="pending-img-remove"
                      onClick={() => removeDraft(d.key)}
                    >
                      <Icon size={10}>{ICON_CLOSE}</Icon>
                    </button>
                  </div>
                ))}
              </div>
            ) : null}
            {docs.length > 0 ? (
              <div className="flex max-w-full flex-wrap items-center gap-2">
                {docs.map((d) => (
                  <span
                    key={d.key}
                    className="pending-doc-chip"
                    data-upload-status={
                      d.ack !== null ? 'ready' : d.failed ? 'failed' : 'uploading'
                    }
                  >
                    <span className="pending-doc-icon">
                      <Icon size={16}>{ICON_FILE_TEXT}</Icon>
                    </span>
                    <span className="min-w-0 max-w-40 flex-1">
                      <span
                        className="pending-doc-name"
                        title={`${d.file.name} · ${formatSize(d.file.size)}`}
                      >
                        {d.file.name}
                      </span>
                      <span className="pending-doc-type">{fileTypeOf(d.file.name)}</span>
                    </span>
                    {d.ack !== null ? (
                      <span className="shrink-0 text-xs text-[var(--muted)]">✓</span>
                    ) : d.failed ? (
                      <span className="flex shrink-0 items-center gap-1 whitespace-nowrap text-xs text-[var(--error)]">
                        上传失败
                        <button
                          type="button"
                          aria-label={`重试上传 ${d.file.name}`}
                          data-testid="attachment-retry"
                          className="cursor-pointer underline underline-offset-2"
                          onClick={() => retryDraft(d.key)}
                        >
                          重试
                        </button>
                      </span>
                    ) : (
                      <span className="shrink-0 text-xs text-[var(--muted)]">上传中…</span>
                    )}
                    <button
                      type="button"
                      aria-label={`移除附件 ${d.file.name}`}
                      className="pending-doc-remove"
                      onClick={() => removeDraft(d.key)}
                    >
                      <Icon size={10}>{ICON_CLOSE}</Icon>
                    </button>
                  </span>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}
        {/* 运行中提交去向选择器已退役（item 331 Q1）：三选一 chips 常驻行拆除——
            去向选择降为发送钮旁「去向」菜单触发器（右簇 composer-tools-right 内，
            ComposerMenu 基座），默认注入当前轮；审批挂起锁定强制排队（见下方触发器） */}
        <textarea
          ref={onTextarea}
          aria-label="消息输入框"
          className="composer-textarea"
          rows={1}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onPaste={onPaste}
          onKeyDown={(e) => {
            // Enter 发送、Shift+Enter 换行；IME 组合期 Enter 是候选词确认，不触发
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              submit(props.running ? 'steer' : 'send');
            }
          }}
          placeholder={placeholder}
        />
        {/* 工具行（参照 group/toolbar flex items-end gap-3）：左「+」附件，右圆环 +
            发送 / 打断（同一枚圆形钮位——参照 STOP 替换 SEND 的单钮语义） */}
        <div className="composer-tools">
          <div className="composer-tools-left">
            {/* 附件入口：隐藏 file input 多选（期B B3：运行期也开放——运行中补图
                走 POST /steer 注入当前轮，不打断运行；提交钮文案区分排队/注入） */}
            {props.upload ? (
              <>
                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  className="hidden"
                  aria-hidden
                  data-testid="attachment-input"
                  onChange={(e) => pickFiles(e.target.files)}
                />
                <button
                  type="button"
                  aria-label="添加附件"
                  title="添加附件"
                  className="tool-btn"
                  data-testid="attachment-button"
                  onClick={() => fileInputRef.current?.click()}
                >
                  <Icon size={16}>{ICON_PLUS}</Icon>
                </button>
              </>
            ) : null}
            {/* vision 门控提示（审计 P3 #24 对齐参考实现 plus-menu-hint 文案）：
                无 VL 模型时「+」旁常显——图片被拒收的在场解释 */}
            {props.upload && props.visionEnabled === false ? (
              <span className="text-[11px] text-[var(--muted)]" data-testid="vision-hint">
                当前模型不支持图片输入
              </span>
            ) : null}
          </div>
          <div className="composer-tools-right">
            {/* 上下文容量圆环（参照 chat-context-usage-trigger：幽灵图标钮位、
                悬停显面板） */}
            <UsageIndicator usage={props.usage ?? null} />
            {/* 会话配置选择器（收纳重构批：右簇常驻触发器「⚙ 会话配置」，对齐
                zcode 密度）。四档快切批终稿：菜单只留思考等级段（审批策略段
                退役——审批走下方四档快切唯一面，气泡不与快切重复；owner 裁定
                思考等级等细设置仍在气泡内）；点 pill 即改即存不关浮层（连续
                调段）；running 期可见可改（变更走 PATCH settings 下一轮生效，
                不打断在途轮——owner 裁定推翻旧「运行期隐藏」口径） */}
            {props.sessionControls ? (
              <ComposerMenu
                testid="composer-controls-menu"
                ariaLabel="会话配置"
                triggerTitle="会话配置（思考等级）"
                items={buildControlItems(props.sessionControls)}
                onSelect={(v) => {
                  const idx = v.indexOf(':');
                  if (idx <= 0) return;
                  // 气泡只承载思考等级段（审批策略走四档快切独立 onSelect）
                  const field = v.slice(0, idx) as 'thinkingLevel';
                  const raw = v.slice(idx + 1);
                  props.sessionControls!.onControlChange({ [field]: raw });
                }}
                trigger={
                  <>
                    <Icon size={14}>{ICON_SETTINGS}</Icon>
                    <span className="composer-menu-trigger-label">会话配置</span>
                    <Icon size={12}>{ICON_CHEVRON_DOWN}</Icon>
                  </>
                }
              />
            ) : null}
            {/* 审批策略四档快切（对齐 Claude Code 四档下拉——owner 裁定：右簇模型
                选择旁独立控件；会话配置气泡审批段随之退役，快切=审批策略唯一 UI
                面）。四档词表集中 sessionSettings.APPROVAL_QUICK_TIERS 单点维护
                （Backend 已定案：ask_when_needed/accept_edits/auto_approve/
                full_access，见常量表注记；服务端拒绝未知值时 ChatPage
                onControlChange 错误 toast 透出、不 reload——本控件受控回显原值即
                天然回退，无乐观更新不炸 UI）。变更走既有 onControlChange→PATCH
                settings 全字段替换（下一轮生效，不打断在途轮） */}
            {props.sessionControls ? (
              <ComposerMenu
                testid="composer-approval-menu"
                ariaLabel="审批策略"
                triggerTitle="审批策略（请求批准 / 接受编辑 / 替我批准 / 完全访问）"
                align="right"
                items={buildApprovalItems(props.sessionControls)}
                onSelect={(v) => {
                  props.sessionControls!.onControlChange({ approvalPolicy: v });
                }}
                trigger={
                  <>
                    {approvalTriggerIcon(props.sessionControls.approvalPolicy)}
                    <span className="composer-menu-trigger-label">
                      {approvalTriggerLabel(props.sessionControls.approvalPolicy)}
                    </span>
                    <Icon size={12}>{ICON_CHEVRON_DOWN}</Icon>
                  </>
                }
              />
            ) : null}
            {/* 模型快切富菜单（控件 zcode 化批：ComposerMenu 基座——菜单项=图标+
                displayName+供应商次级说明+当前项勾选；触发器 pill=当前模型名+
                chevron，置发送钮左侧对齐 zcode 底栏右簇）。首项=默认模型占位
                （value ''，session.modelId null 时后端按 isDefault 锚路由——
                占位语义保留）；running 期可见可改（快切只改 settings 下一轮
                生效，不打断在途轮——owner 裁定推翻旧「快切不介入在途轮」口径，
                与 steer 队列并存无冲突：队列管消息、控件改 settings） */}
            {props.modelSelector ? (
              <ComposerMenu
                testid="composer-model-menu"
                ariaLabel="切换模型"
                triggerTitle="切换模型"
                align="right"
                trigger={
                  <>
                    <Icon size={14}>{ICON_BRAIN}</Icon>
                    <span className="composer-menu-trigger-label">
                      {props.modelSelector.label ?? '默认模型'}
                    </span>
                    <Icon size={12}>{ICON_CHEVRON_DOWN}</Icon>
                  </>
                }
                items={[
                  {
                    value: '',
                    title: '默认模型',
                    desc: props.modelSelector.emptyHint ? '当前未指定模型' : '跟随团队默认设置',
                    icon: <Icon size={14}>{ICON_BRAIN}</Icon>,
                    selected:
                      props.modelSelector.value == null ||
                      !props.modelSelector.options.some(
                        (o) => o.value === props.modelSelector!.value,
                      ),
                  },
                  ...props.modelSelector.options.map((o) => ({
                    value: o.value,
                    title: o.label,
                    desc: o.desc,
                    icon: <Icon size={14}>{ICON_BRAIN}</Icon>,
                    selected: o.value === props.modelSelector!.value,
                  })),
                  ...(props.modelSelector.emptyHint
                    ? [
                        {
                          value: '__go_providers__',
                          title: props.modelSelector.emptyHint.text,
                          icon: <Icon size={14}>{ICON_PLUS}</Icon>,
                        },
                      ]
                    : []),
                ]}
                onSelect={(v) => {
                  if (v === '__go_providers__') {
                    props.modelSelector!.emptyHint?.onGo();
                    return;
                  }
                  props.modelSelector!.onModelChange(v === '' ? null : v);
                }}
              />
            ) : null}
            {/* 运行中提交去向菜单（item 331 Q1：chips 常驻行退役后的去向唯一面）：
                触发器回显当前去向（挂起锁定显「排队（审批结束后自动处理）」/附件草稿
                锁定显「附件随本轮」）；菜单三项=注入当前轮（默认）/排队/下一轮
                优先（词表 SUBMIT_PLAN_OPTIONS 单源，desc 即原 title 词表）；粘性
                保持（跨 rerender 不重置）。挂起降噪：触发器禁用强制排队——
                canAutoDispatch 挂起期不派发，注入/下一轮优先在挂起态不成立。与
                四档审批快切/模型快切/
                会话配置并存正交：那些改 settings 下一轮生效，本菜单只决定「本次提交
                怎么送」 */}
            {props.running ? (
              <>
                <ComposerMenu
                  testid="composer-plan-menu"
                  ariaLabel="发送去向"
                  triggerTitle={planTriggerTitle}
                  align="right"
                  disabled={planLocked}
                  items={SUBMIT_PLAN_OPTIONS.map((o) => ({
                    value: o.value,
                    title: o.label,
                    desc: o.title,
                    selected: o.value === effectivePlan,
                  }))}
                  onSelect={(v) => {
                    if (v === 'queue' || v === 'injectNow' || v === 'nextRound')
                      setSubmitPlan(v);
                  }}
                  trigger={
                    <>
                      <span className="composer-menu-trigger-label">{planTriggerLabel}</span>
                      <Icon size={12}>{ICON_CHEVRON_DOWN}</Icon>
                    </>
                  }
                />
                {showPlanBadge ? (
                  <span
                    className="composer-send-plan-badge"
                    data-testid="composer-send-plan-badge"
                    title={`本次提交去向：${planOption?.label ?? ''}（非默认去向）`}
                  >
                    {planOption?.label}
                  </span>
                ) : null}
              </>
            ) : null}
            {props.running ? (
              /* 运行中单钮两态：空文本=打断方块；有文本=按提交去向分流（注入
                 当前轮=steer 直达不打断（默认）；排队=加入本地队列 FIFO 自动处理；
                 下一轮优先=入队置队首当前轮结束后第一个发出；带附件草稿时恒=
                 注入当前轮（B3 steer 多模态——附件即本轮意图）；审批挂起强制
                 排队）。label/title 随去向回显（提交去向诚实呈现） */
              text.trim().length > 0 || drafts.some((d) => d.ack !== null) ? (
                <button
                  type="submit"
                  disabled={props.disabled}
                  aria-label={hasAckedDrafts ? '注入当前轮' : (planOption?.sendLabel ?? '注入当前轮')}
                  title={
                    hasAckedDrafts
                      ? '注入当前轮（不打断运行）——附件随本轮注入'
                      : props.approvalPending
                        ? '加入队列（审批结束后自动处理）'
                        : (planOption?.sendTitle ??
                          '立即注入当前轮（不打断运行）——steer 注入进行中轮次，不中断当前 run')
                  }
                  className="tool-btn pill-btn"
                >
                  <Icon size={16}>{ICON_ARROW_UP}</Icon>
                </button>
              ) : (
                <button
                  type="button"
                  className="tool-btn stop-btn"
                  aria-label="打断"
                  title="打断"
                  data-testid="composer-stop"
                  onClick={props.onCancel}
                >
                  <Icon size={16}>{ICON_SQUARE_FILL}</Icon>
                </button>
              )
            ) : (
              <button
                type="submit"
                disabled={props.disabled || text.trim().length === 0 || uploading}
                aria-label="发送"
                title={uploading ? '附件上传中，落定后可发送' : '发送 (Enter)'}
                className="tool-btn send-btn"
                data-testid="composer-send"
              >
                <Icon size={16}>{ICON_ARROW_UP}</Icon>
              </button>
            )}
          </div>
        </div>
      </form>
      {/* 附件数量上限提示（参照 attachment error 行：框下警示文字，3 秒消退） */}
      {limitNotice ? (
        <p className="composer-notice" data-testid="attachment-limit-notice">
          <Icon size={16} className="mt-0.5 shrink-0">
            {ICON_INFO}
          </Icon>
          最多只能添加 8 个附件
        </p>
      ) : null}
    </div>
  );
}

// ---- 审批策略四档快切（对齐 Claude Code——owner 裁定右簇独立控件，会话配置
//      气泡审批段退役，快切=审批策略唯一 UI 面）----

/** 四档 icon 键 → 现有 feIcons 集合映射（键源 APPROVAL_QUICK_TIERS[].icon）：
 *  ICON_HAND 在集即用；缺档从现有集合挑近似（编辑=文件代码 / 批准=勾 / 完全
 *  访问=终端）——禁新增图标依赖。 */
const APPROVAL_TIER_ICONS: Record<string, ReactNode> = {
  hand: <Icon size={14}>{ICON_HAND}</Icon>,
  edit: <Icon size={14}>{ICON_FILE_CODE}</Icon>,
  check: <Icon size={14}>{ICON_CHECK}</Icon>,
  terminal: <Icon size={14}>{ICON_TERMINAL}</Icon>,
};
/** 未命中档位图标时的中性兜底（请求批准形态）。 */
const APPROVAL_TIER_ICON_FALLBACK = <Icon size={14}>{ICON_HAND}</Icon>;

/** 审批存量别名归一（原 buildControlItems 内联逻辑上提共用）：历史显式值
 *  if_needed ≡ ask_when_needed（同「按需确认」语义——存量会话正确高亮），
 *  新写入统一 ask_when_needed 与后端定稿同域。 */
function normalizeApproval(v: string | null): string | null {
  return v === 'if_needed' ? 'ask_when_needed' : v;
}

/** 四档快选菜单 items（对齐 Claude Code 四档形态：icon+label+desc+选中勾——
 *  ComposerMenu 基座 menuitem 行）。词表集中 sessionSettings
 *  APPROVAL_QUICK_TIERS（Backend 已定案，单点改）；选中态按 normalizeApproval
 *  归一后的 effective 值命中档位，四档外存量值（如 always_confirm）不选中
 *  任何档（诚实显示，不伪造映射）。 */
function buildApprovalItems(c: NonNullable<ComposerProps['sessionControls']>): ComposerMenuItem[] {
  const approval = normalizeApproval(c.approvalPolicy);
  return APPROVAL_QUICK_TIERS.map((t) => ({
    value: t.value,
    title: t.label,
    desc: t.desc,
    icon: APPROVAL_TIER_ICONS[t.icon] ?? APPROVAL_TIER_ICON_FALLBACK,
    selected: approval === t.value,
  }));
}

/** 四档快切触发器回显文案：命中档位显档名；四档外存量值显存量标签（APPROVAL_
 *  LABELS 兜底）/原值；未设置显「审批策略」中性占位。 */
function approvalTriggerLabel(v: string | null): string {
  const approval = normalizeApproval(v);
  if (!approval) return '审批策略';
  return (
    APPROVAL_QUICK_TIERS.find((t) => t.value === approval)?.label ??
    APPROVAL_LABELS[approval] ??
    approval
  );
}

/** 四档快切触发器图标：命中档位用档图标；未命中（四档外存量值/未设置）用
 *  请求批准中性兜底。 */
function approvalTriggerIcon(v: string | null): ReactNode {
  const approval = normalizeApproval(v);
  const tier = approval ? APPROVAL_QUICK_TIERS.find((t) => t.value === approval) : undefined;
  return (tier && APPROVAL_TIER_ICONS[tier.icon]) ?? APPROVAL_TIER_ICON_FALLBACK;
}

/** 会话配置菜单 items 组装（四档快切批终稿）：气泡只留思考等级段（审批策略段
 *  退役——审批走右簇四档快切唯一面，气泡不与快切重复；任务类型段更早已随
 *  owner 裁定移除）。无「跟随默认」占位（owner 裁定只留具体选项；null=未显式
 *  设置无选中态、组头 currentLabel 显「默认」——服务端运行时尚无全局默认解析
 *  回显链，不伪造选中态，A 档诚实显示）。值表复用 sessionSettings 常量（同一
 *  受控词表，防双份漂移）。 */
function buildControlItems(c: NonNullable<ComposerProps['sessionControls']>): ComposerMenuItem[] {
  const thinking = c.thinkingLevel;
  return [
    {
      value: '',
      title: '',
      group: '思考等级',
      currentLabel: thinking ? (THINKING_LABELS[thinking] ?? thinking) : '默认',
      pills: THINKING_LEVELS.map((v) => ({
        value: `thinkingLevel:${v}`,
        label: THINKING_LABELS[v] ?? v,
        selected: thinking === v,
      })),
    },
  ];
}

/** 文件名 → 类型标签（扩展名大写；无扩展名回落「文件」）——文档胶囊副标题。 */
function fileTypeOf(name: string): string {
  const ext = /\.([A-Za-z0-9]{1,8})$/.exec(name)?.[1];
  return ext ? ext.toUpperCase() : '文件';
}
