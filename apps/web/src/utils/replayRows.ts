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
 * 提取 codec 行 meta.parts 里的全部 FunctionCall part。
 * callId 回退口径对齐 translate.rs：FunctionCall.id 为 None（Gemini 类）→ 用工具名。
 */
export function codecCallsOf(meta: unknown): CodecFunctionCall[] {
  const row = asObject(meta);
  const parts = isCodecRowMeta(meta) && row ? (row.parts as unknown[]) : [];
  const out: CodecFunctionCall[] = [];
  for (const p of parts) {
    const o = asObject(p);
    if (!o || !('name' in o) || !('args' in o)) continue;
    const name = str(o['name']);
    if (!name) continue;
    const id = str(o['id']);
    let argsText = '';
    if (typeof o['args'] === 'string') argsText = o['args'];
    else if (o['args'] !== undefined && o['args'] !== null) {
      try {
        argsText = JSON.stringify(o['args']);
      } catch {
        argsText = '';
      }
    }
    out.push({ callId: id || name, name, argsText });
  }
  return out;
}

/** codec FunctionResponse part 引用（camelCase 包裹：{"functionResponse":{"name","response"},"id"?}）。 */
export interface CodecFunctionResponse {
  callId: string;
  name: string;
  response: unknown;
}

/** 提取 codec 行 meta.parts 里的全部 FunctionResponse part（callId 回退同 FunctionCall）。 */
export function codecResultsOf(meta: unknown): CodecFunctionResponse[] {
  const row = asObject(meta);
  const parts = isCodecRowMeta(meta) && row ? (row.parts as unknown[]) : [];
  const out: CodecFunctionResponse[] = [];
  for (const p of parts) {
    const o = asObject(p);
    if (!o) continue;
    const fr = asObject(o['functionResponse']);
    if (!fr) continue;
    const name = str(fr['name']);
    const id = str(o['id']);
    out.push({
      callId: id || name || 'unknown',
      name: name || 'unknown',
      response: fr['response'],
    });
  }
  return out;
}

/** 提取 codec 行 meta.parts 里的 thinking 文本（THINKING 行正文在 parts，text 列为 None）。 */
export function codecThinkingOf(meta: unknown): string {
  const row = asObject(meta);
  const parts = isCodecRowMeta(meta) && row ? (row.parts as unknown[]) : [];
  const texts: string[] = [];
  for (const p of parts) {
    const o = asObject(p);
    const t = o ? o['thinking'] : null;
    if (typeof t === 'string' && t) texts.push(t);
  }
  return texts.join('\n');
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

/** ask_user 入参问题文本提取（真机双键形态兼容）：
 * `{"questions": "[{\"question\": ...}]"}`（JSON 串数组——取首项 question）与
 * `{"question": ""}`（直挂字符串，可能空串）。无有效问题文本返回空串。 */
export function extractAskQuestion(args: Record<string, unknown> | null): string {
  if (!args) return '';
  const direct = args['question'];
  if (typeof direct === 'string' && direct.trim()) return direct.trim();
  const raw = args['questions'];
  if (typeof raw !== 'string' || !raw.trim()) return '';
  try {
    const parsed: unknown = JSON.parse(raw);
    if (Array.isArray(parsed)) {
      const first = asObject(parsed[0]);
      const q = first ? first['question'] : null;
      if (typeof q === 'string' && q.trim()) return q.trim();
    }
  } catch {
    /* 非法 JSON 串——回落空串 */
  }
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
