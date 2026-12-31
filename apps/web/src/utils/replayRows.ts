// 历史回放行（EventDto）的双形态解析纯函数。
//
// 落库行有两种 meta 形态（根因排查结论，勿混淆）：
// 1. 业务行（agent 翻译层 translate.rs row_json 落库）：text=工具名/错误正文，
//    meta 为窄对象 {callId, args?} / {callId, response, isError} / {runId} /
//    {functionCallId, args} 等；
// 2. codec 行（Runner 落库，meta=session-store RowMeta）：text=模型伴随文本
//    （Text part 拼接——TOOL_CALL 行通常为 None 或思考/说明文本，不是工具名！），
//    工具名/参数在 meta.parts 的 FunctionCall part，结果在 FunctionResponse part。
// 真机截图"unknown 工具卡泛滥 / 思考文本装进工具卡"即 codec 行被按业务行口径
// 解读所致——本模块按形态分流，前端兜底（只读对照 crates，禁改 crates/**）。

/**
 * codec RowMeta 形态识别（真机证据口径）：meta 为对象且带 actions 对象键
 * （session-store RowMeta 恒有 actions；业务行 meta 窄对象无该键）。
 * 证据会话 01a24dcf：codec 行（role2，meta.actions 存在）与业务行（role4 或
 * meta 无 actions）并存——分流渲染的判定锚。
 */
export function isCodecRowMeta(meta: unknown): boolean {
  if (typeof meta !== 'object' || meta === null || Array.isArray(meta)) return false;
  const actions = (meta as Record<string, unknown>)['actions'];
  return typeof actions === 'object' && actions !== null;
}

function asObject(v: unknown): Record<string, unknown> | null {
  if (v && typeof v === 'object' && !Array.isArray(v)) return v as Record<string, unknown>;
  return null;
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : '';
}

/** codec FunctionCall part 引用（untagged 平铺 JSON：{"name","args","id"?}）。 */
export interface CodecFunctionCall {
  callId: string;
  name: string;
  argsText: string;
}

/**
 * codec 行 parts 的有序切片：一步模型响应的组成部分，按模型输出顺序排列
 * （思考 → 正文 → 函数调用可交错）。回放按此顺序落行——思考块 / 正文段 / 工具
 * 卡各成一行（对齐参照实现 reasoning → assistantText → toolCall 的行序）。
 */
export type CodecPart =
  | { type: 'thinking'; text: string }
  | { type: 'text'; text: string }
  | { type: 'call'; callId: string; name: string; argsText: string }
  | {
      type: 'result';
      callId: string;
      name: string;
      response: unknown;
      /** 带内联图（functionResponse.inline_data）时的 UI 视图：轻量 response 合并
       * {base64, mimeType}（item 282 C-1）——展示层经它拿到与实时 SSE 同形的
       * {mimeType, base64}（screenshotImageOf 直出 data URL）；原始 response 仍是
       * 摘要/错误判定与模型上下文口径。无图时缺省。 */
      uiResponse?: unknown;
    };

function callIdOf(id: unknown, fallback: string): string {
  return str(id) || fallback;
}

function argsTextOf(args: unknown): string {
  if (typeof args === 'string') return args;
  if (args !== undefined && args !== null) {
    try {
      return JSON.stringify(args);
    } catch {
      return '';
    }
  }
  return '';
}

/**
 * codec FunctionResponse part 的 inline_data 首图解析（item 282 C-1，C-3 双读）：
 * adk-core InlineData 落库形态 `{mime_type, data}`（snake_case 真实形态；防御性
 * 兼看 camelCase `inlineData` / `mimeType`）。取 inline_data 数组首个 mime 以
 * image/ 开头且字节/文本非空的元素。`data` 双形态兼容（C-3 治理 base64 字符串化）：
 * - string（后端新行）：标准 base64 文本，校验合法后直接使用（不重编码）；
 * - number[]（存量行）：字节数组按 ~0x8000 分块 String.fromCharCode + btoa
 *   编码（防大数组 apply 栈溢出）。
 * 无图 / 空数组 / 空串 / 非法 base64 / 非数值元素等 malformed → 跳过该元素；
 * 全部不合法 → null。
 */
export function inlineImageOf(
  fr: Record<string, unknown>,
): { mimeType: string; base64: string } | null {
  const raw = fr['inline_data'] ?? fr['inlineData'];
  if (!Array.isArray(raw)) return null;
  for (const item of raw) {
    const o = asObject(item);
    if (!o) continue;
    const mime = str(o['mime_type']) || str(o['mimeType']);
    if (!mime.toLowerCase().startsWith('image/')) continue;
    const base64 = base64OfInlineData(o['data']);
    if (!base64) continue;
    return { mimeType: mime, base64 };
  }
  return null;
}

/** 标准 base64 文本形态：主体字母表 + 至多两个尾部 '='（长度 4 对齐另判——空串/错位
 * padding/内嵌空白一律非法）。 */
const BASE64_TEXT_RE = /^[A-Za-z0-9+/]+={0,2}$/;

function isBase64Text(s: string): boolean {
  return s.length > 0 && s.length % 4 === 0 && BASE64_TEXT_RE.test(s);
}

/**
 * inline_data.data → base64（双读）：
 * - string：合法标准 base64 文本直接返回（后端 STANDARD engine 产物）；
 *   空串 / 非 4 对齐 / 非法字符 / 异常 padding 视为 malformed → null；
 * - number[]：分块编码（防栈溢出；非数值/非有限元素视为 malformed → null）；
 * - 其余类型（number/object/null/undefined）→ null。
 */
function base64OfInlineData(data: unknown): string | null {
  if (typeof data === 'string') return isBase64Text(data) ? data : null;
  if (!Array.isArray(data) || data.length === 0) return null;
  const CHUNK = 0x8000;
  let binary = '';
  for (let i = 0; i < data.length; i += CHUNK) {
    const end = Math.min(i + CHUNK, data.length);
    let s = '';
    for (let j = i; j < end; j++) {
      const b = data[j];
      if (typeof b !== 'number' || !Number.isFinite(b)) return null;
      s += String.fromCharCode(b & 0xff);
    }
    binary += s;
  }
  try {
    return btoa(binary);
  } catch {
    return null;
  }
}

/** 提取 codec 行 meta.parts 的有序切片（非 codec 行 / 无 parts → 空数组）。 */
export function codecPartsOf(meta: unknown): CodecPart[] {
  const row = asObject(meta);
  const parts = isCodecRowMeta(meta) && row ? (row.parts as unknown[]) : [];
  const out: CodecPart[] = [];
  for (const p of parts) {
    const o = asObject(p);
    if (!o) continue;
    if (typeof o['thinking'] === 'string' && o['thinking']) {
      out.push({ type: 'thinking', text: o['thinking'] });
      continue;
    }
    if (typeof o['text'] === 'string' && o['text']) {
      out.push({ type: 'text', text: o['text'] });
      continue;
    }
    if ('name' in o && 'args' in o) {
      const name = str(o['name']);
      if (name)
        out.push({
          type: 'call',
          callId: callIdOf(o['id'], name),
          name,
          argsText: argsTextOf(o['args']),
        });
      continue;
    }
    const fr = asObject(o['functionResponse']);
    if (fr) {
      const name = str(fr['name']);
      const response = fr['response'];
      const img = inlineImageOf(fr);
      // UI 视图：轻量 response 全部字段保留 + 注入与实时 SSE 同形的
      // {base64, mimeType}（screenshotImageOf 直出）；response 非对象时只给图字段
      const uiResponse: unknown = img
        ? { ...(asObject(response) ?? {}), base64: img.base64, mimeType: img.mimeType }
        : undefined;
      out.push({
        type: 'result',
        callId: callIdOf(o['id'], name || 'unknown'),
        name: name || 'unknown',
        response,
        ...(uiResponse !== undefined ? { uiResponse } : {}),
      });
    }
  }
  return out;
}

/** 提取 codec 行 meta.parts 里的全部 FunctionCall part。
 * callId 回退口径对齐 translate.rs：FunctionCall.id 为 None（Gemini 类）→ 用工具名。 */
export function codecCallsOf(meta: unknown): CodecFunctionCall[] {
  return codecPartsOf(meta).flatMap((p) =>
    p.type === 'call' ? [{ callId: p.callId, name: p.name, argsText: p.argsText }] : [],
  );
}

/** codec FunctionResponse part 引用（camelCase 包裹：{"functionResponse":{"name","response"},"id"?}）。 */
export interface CodecFunctionResponse {
  callId: string;
  name: string;
  response: unknown;
  /** 带内联图时的 UI 视图（见 CodecPart result.uiResponse）；无图缺省。 */
  uiResponse?: unknown;
}

/** 提取 codec 行 meta.parts 里的全部 FunctionResponse part（callId 回退同 FunctionCall）。 */
export function codecResultsOf(meta: unknown): CodecFunctionResponse[] {
  return codecPartsOf(meta).flatMap((p) =>
    p.type === 'result'
      ? [
          {
            callId: p.callId,
            name: p.name,
            response: p.response,
            ...(p.uiResponse !== undefined ? { uiResponse: p.uiResponse } : {}),
          },
        ]
      : [],
  );
}

/** 提取 codec 行 meta.parts 里的 thinking 文本（THINKING 行正文在 parts，text 列为 None）。 */
export function codecThinkingOf(meta: unknown): string {
  return codecPartsOf(meta)
    .flatMap((p) => (p.type === 'thinking' ? [p.text] : []))
    .join('\n');
}

/** 业务行 meta 的窄形态（有顶层 callId 字符串键——RowMeta 无该键）。 */
export function businessCallIdOf(meta: unknown): string | null {
  const o = asObject(meta);
  if (!o) return null;
  const id = str(o['callId']);
  return id || null;
}

/** 长文本中段截断（与 toolDisplay 同规则；独立实现避免渲染层依赖倒灌回放层）。 */
function truncateMid(s: string, max: number): string {
  if (s.length <= max) return s;
  const half = Math.floor((max - 1) / 2);
  return `${s.slice(0, half)}…${s.slice(-half)}`;
}

function argText(o: Record<string, unknown> | null, keys: string[]): string {
  for (const k of keys) {
    const v = o?.[k];
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return '';
}

function parseArgsObject(argsText?: string): Record<string, unknown> | null {
  if (!argsText) return null;
  try {
    const v: unknown = JSON.parse(argsText);
    return asObject(v);
  } catch {
    return null;
  }
}

/**
 * 工具显示标签派生（真机 unknown 泛滥的前端兜底）：
 * tool 非空原样返回；空名时从参数可辨识字段派生（command/path/file_path/pattern/glob），
 * 仍无法辨识才回落 unknown。
 */
export function deriveToolLabel(tool: string, argsText?: string): string {
  const t = (tool ?? '').trim();
  if (t && t !== 'unknown') return t;
  const a = parseArgsObject(argsText);
  const cmd = argText(a, ['command', 'cmd']);
  if (cmd) return `shell · ${truncateMid(cmd, 48)}`;
  const p = argText(a, ['path', 'file_path', 'file']);
  if (p) return `文件操作 · ${truncateMid(p, 48)}`;
  const pat = argText(a, ['pattern', 'glob', 'query']);
  if (pat) return `搜索 · ${truncateMid(pat, 48)}`;
  return 'unknown';
}

/**
 * 工具结果摘要派生（回放 summary 不再恒空——真机证据口径）：
 * response 带 error 键 → error 文本截断；对象 → JSON pretty 截断（真实输出可见）；
 * 标量 → String 截断；无内容 → 空串（unknown 卡回落「结果未记录」）。
 * 红显判定由展示侧按 item.status 承担（failed 红、其余中性）。
 */
export function deriveResultSummary(response: unknown): string {
  const o = asObject(response);
  if (o) {
    const err = o['error'];
    if (typeof err === 'string' && err.trim()) return truncateMid(err.trim(), 160);
    try {
      const pretty = JSON.stringify(o, null, 2);
      return pretty ? truncateMid(pretty, 300) : '';
    } catch {
      return '';
    }
  }
  if (response === null || response === undefined) return '';
  if (typeof response === 'string') return truncateMid(response, 160);
  if (typeof response === 'number' || typeof response === 'boolean') return String(response);
  return '';
}

/** 历史占位句判定（后端抑制只管新增，回放兼容存量行）：审批占位正文开头标记。 */
export function isPlaceholderConfirmation(text: string | null): boolean {
  return (text ?? '').startsWith('Tool confirmation required');
}

/** isError 判定（对齐 translate.rs：response 带 error 键视为失败，codec 行无 isError 字段）。 */
export function isErrorResponse(response: unknown): boolean {
  const o = asObject(response);
  const err = o?.['error'];
  return !(err === undefined || err === null);
}

/**
 * 确认挂起响应判定（对齐 adk-core CONFIRMATION_PENDING_STATUS 口径——translate.rs
 * 流式侧 C2 修复的同款豁免，回放侧补齐）：`{"error": "...", "status":
 * "confirmation_pending"}` 是审批回路的等待中间态而非工具失败。两处消费：
 * - 业务行：C2 修复前落库的 isError=true 旧行按此豁免（response 实体仍带挂起标记）
 * - codec 行：isErrorResponse 只查 error 键，codec 落库行无 isError 字段——挂起
 *   响应带 error 键会被误判 failed 红卡（用户实测死锁链的一环）
 */
export function isConfirmationPendingResponse(response: unknown): boolean {
  const o = asObject(response);
  return o?.['status'] === 'confirmation_pending';
}

/**
 * 中断未知响应判定（adk-core OUTCOME_UNKNOWN_STATUS 口径——adk-runner
 * answer_interrupted 在 run 被取消/异常收尾时给 in-flight 调用补发
 * `outcome_unknown_response`，固定形态 `{ status: "outcome_unknown", detail:
 * "the run was cancelled while ..." }`）：结构化判定不打 ✓ 成功暗示、不落
 * "等待审批"误导措辞——工具卡落 aborted 中性终态渲染"已中止"（审计 P2）。
 * 实时 tool_call_finished 与回放 applyResult 两处同源共用。
 */
export function isOutcomeUnknownResponse(response: unknown): boolean {
  const o = asObject(response);
  return o?.['status'] === 'outcome_unknown';
}

/**
 * model_switched 事件的 from/to 解析（该 kind 现无写入方，防御性支持）：
 * meta {from,to} 优先；text "A -> B" / "A → B" 形态兜底；均无返回 null（仅显示"模型已切换"）。
 */
export function modelSwitchOf(
  meta: unknown,
  text: string | null,
): { from: string; to: string } | null {
  const o = asObject(meta);
  const from = str(o?.['from']);
  const to = str(o?.['to']);
  if (from && to) return { from, to };
  const t = (text ?? '').trim();
  const m = /^(.+?)\s*(?:->|→)\s*(.+)$/.exec(t);
  if (m && m[1] && m[2]) return { from: m[1].trim(), to: m[2].trim() };
  if (from || to) return { from: from || '?', to: to || '?' };
  return null;
}

/** 用户行附件轻引用（item 186 期B B2 正法 → item 272 G2 泛化）：codec 行
 * meta.parts 里带 annotations.fileId 锚的 InlineData（user_content_of 归一化时
 * 注锚——后端 executor.rs 同源）。锚面为自由 JSON，前端只消费 fileId/mime/size
 * 三键。G2 起不再限 image/*：非图附件同走 /api/files/{id} 通道（回放下载胶囊
 * ——前端拿字节直出，不新增端点形态）。无锚的存量行返回空——登记限制仅新行
 * 生效（注锚泛化随 Backend 同批，前端按契约先行）。 */
export interface UserAttachmentRef {
  fileId: string;
  mime: string;
  size: number;
  /** wire UploadAck.kind 口径自 mime 推：1 图片 / 3 文件。回放面无 kind 落库，
   * 文档(2)/文件(3) 二分仅上传面 sniff 有据——呈现分支只关心 image 与否。 */
  kind: number;
}

export function userAttachmentRefsOf(meta: unknown): UserAttachmentRef[] {
  const row = asObject(meta);
  const parts =
    isCodecRowMeta(meta) && row && Array.isArray(row.parts) ? (row.parts as unknown[]) : [];
  const out: UserAttachmentRef[] = [];
  for (const p of parts) {
    const o = asObject(p);
    if (!o) continue;
    const mime = str(o['mime_type']);
    const ann = asObject(o['annotations']);
    const fileId = ann ? str(ann['fileId']) : '';
    if (!fileId) continue;
    const size = inlineDataByteLength(o['data']);
    out.push({
      fileId,
      mime,
      size: Number(ann?.['size'] ?? size),
      kind: mime.toLowerCase().startsWith('image/') ? 1 : 3,
    });
  }
  return out;
}

/**
 * inline_data.data 字节数（C-3 治理双读，annotations.size 缺失时的回退口径）：
 * - string（后端新行，标准 base64 文本）：解码长度 = floor(chars*3/4) − padding；
 *   非法 base64（同 inlineImageOf 校验口径：空串/非 4 对齐/非法字符/异常 padding）
 *   回退 0（对齐既有非数组 data 的容错语义）；
 * - number[]（存量行）：原 data.length（沿用旧对象 length 回退口径，零语义漂移）；
 * - 其余形态：0。
 */
function inlineDataByteLength(data: unknown): number {
  if (typeof data === 'string') {
    if (!isBase64Text(data)) return 0;
    const padding = data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0;
    return Math.floor((data.length * 3) / 4) - padding;
  }
  if (typeof data === 'object' && data !== null && 'length' in data) {
    return Number((data as unknown[]).length ?? 0);
  }
  return 0;
}

/**
 * `[附件 file {id}: {mime}]` 标记行剥离（item 272 G3 渲染面防御）：该行是模型
 * 可见 fileId 暴露面（后端单源 executor.rs `attachment_note_line`，以 Text part
 * 进 user turn、codec 落库拼进 text 列）——Backend 同批在锚层剥离（主改），本
 * 函数只兜锚层剥离未生效的窗口：旧会话回放（text 列已落标记行）与联调窗口
 * （后端未部署）。与后端剥离不双改：前端只做渲染面过滤，不动锚层数据。
 *
 * 格式常量与 executor.rs `attachment_note_line` 互锚（前端无共享通道、注释锚定
 * ——与 GOAL_ 前缀同款先例）：`[附件 file <uuid>: <mime>]`。防误剥：仅整行
 * 精确匹配才剥（UUID 8-4-4-4-12 hex 收紧 + mime 非空白非括号 token）——行中
 * 句式/近似句式（非 uuid、带前后缀）一律保留。
 */
const ATTACHMENT_NOTE_LINE_RE =
  /^\[附件 file [0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}: [^\s[\]]+\]$/i;

export function stripAttachmentNoteLines(text: string): string {
  if (!text.includes('[附件 file ')) return text;
  return text
    .split(/\r?\n/)
    .filter((line) => !ATTACHMENT_NOTE_LINE_RE.test(line))
    .join('\n');
}
