// ask_user 提问卡结构化解析纯函数（对齐 cortex utils/askUserCard.js 的解析与
// 提交组装面，供 InteractionCard ask 模式渲染 + vitest 逐函数覆盖）。
//
// 工具 args 实测两种形态（真机 DB 实证，勿混淆）：
// 1. `{"questions": "<JSON 字符串化的数组>"}`——数组元素含 question/header/
//    options[{label,description}]/allow_free_text 等键（模型侧多问队列形态，
//    JSON 串内层需再解析）；
// 2. `{"question": "..."}` 单问简形态（builtin-tools ask_user.rs schema 声明面，
//    等待表 preview 与 SSE approval_requested 同源只带该键）。
// 数据源约束：SSE/等待表 preview 只有形态 2（options 缺失），完整 questions 仅
// 存在于回放行 args（codec FunctionCall part）——解析失败一律回落纯文本形态，
// 不让结构化渲染依赖成为必经路径。

/** 选项（label 正文 + description 副文本；纯字符串选项归一为 {label, description:''}）。 */
export interface AskOption {
  label: string;
  description: string;
}

/** 结构化问题（header 缺省空串=无标题；allow_free_text 缺省 true=允许自由文本）。 */
export interface AskQuestion {
  question: string;
  header: string;
  options: AskOption[];
  allowFreeText: boolean;
}

/** 拒绝回答提交的固定文案（后端 /api/ask-answer 仅收字符串——该文案经 approve
 * 通道作为 FunctionResponse 注入，模型语义可接受；前端以 declined 标记灰显落定）。 */
export const ASK_DECLINED_ANSWER = '（用户选择不回答此问题）';

function str(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function asObject(v: unknown): Record<string, unknown> | null {
  if (v && typeof v === 'object' && !Array.isArray(v)) return v as Record<string, unknown>;
  return null;
}

/** 单个问题条目解析（question 缺失/全空返回 null——不产出空壳问题段）。 */
function askQuestionOf(raw: unknown): AskQuestion | null {
  const o = asObject(raw);
  if (!o) return null;
  const question = str(o['question']);
  if (!question) return null;
  // 选项：{label,description} 与纯字符串双形态归一（cortex 运行态 options 是
  // string[]，真机 DB 形态是 [{label,description}]——解析层统一为对象数组）
  const rawOptions = Array.isArray(o['options']) ? o['options'] : [];
  const options: AskOption[] = [];
  for (const opt of rawOptions) {
    const so = asObject(opt);
    if (so) {
      const label = str(so['label']);
      if (label) options.push({ label, description: str(so['description']) });
    } else if (typeof opt === 'string' && opt.trim()) {
      options.push({ label: opt.trim(), description: '' });
    }
  }
  return {
    question,
    header: str(o['header']),
    options,
    allowFreeText: o['allow_free_text'] !== false,
  };
}

/**
 * 双形态 args 解析 → 问题数组（多问队列顺序）：
 * - `questions` 键：JSON 字符串化数组（内层再解析）/ 直接数组双容——逐项解析；
 * - `question` 键：单问直挂（允许自由文本、无选项——schema 声明面）；
 * - 都无 / 解析失败 / 全空 → 空数组（调用方回落纯文本形态）。
 */
export function parseAskQuestions(args: Record<string, unknown> | null): AskQuestion[] {
  if (!args) return [];
  const raw = args['questions'];
  let list: unknown[] = [];
  if (typeof raw === 'string' && raw.trim()) {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (Array.isArray(parsed)) list = parsed;
    } catch {
      // 非法 JSON 串——回落单问形态（questions 键坏串不吞掉 question 直挂兜底）
    }
  } else if (Array.isArray(raw)) {
    list = raw;
  }
  const parsed = list
    .map(askQuestionOf)
    .filter((q): q is AskQuestion => q !== null);
  if (parsed.length) return parsed;
  const direct = str(args['question']);
  if (!direct) return [];
  return [{ question: direct, header: '', options: [], allowFreeText: true }];
}

/**
 * 提交文本组装（后端 /api/ask-answer 仅收字符串——选项与补充说明组合为单串）：
 * - 选项 + 补充说明 → 「选项 label；补充说明」（补充说明在后、模型语义读全串）；
 * - 仅其一 → 该文本；两者皆空 → null（调用方禁用提交——与后端空白 4101 拒收
 *   口径对称的前端提前拦）。
 */
export function composeAskAnswer(selected: AskOption | null, note: string): string | null {
  const label = selected?.label.trim() ?? '';
  const noteText = (note ?? '').trim();
  if (label && noteText) return `${label}；${noteText}`;
  if (label) return label;
  if (noteText) return noteText;
  return null;
}

/** 提交就绪判定（选了选项或写了补充说明即可提交；两者皆空禁用——对齐 cortex）。 */
export function askSubmitReady(selected: AskOption | null, note: string): boolean {
  return selected !== null || (note ?? '').trim() !== '';
}
