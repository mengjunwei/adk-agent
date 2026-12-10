// 思考行展示语义纯函数（对齐参照实现 reasoning 行 Zkn / wOn / AOn / DOn）：
// 流式尾行提取、时长秒数与文案、回放时长估算。全部纯函数——chatFlow 派生与
// ReasoningRow 渲染共用，vitest 逐函数覆盖。

/** 流式尾行（参照 DOn 的返回形态）：key = 行号（行切换触发滚动），text = 行文本。 */
export interface ReasoningLine {
  key: string;
  text: string;
}

/**
 * 思考流式行取尾行（参照 DOn）：规范化换行后取最后一个非空行；全空返回 null
 * （流式无文本时行不渲染——参照 Zkn 的 streaming && !text 守卫）。
 */
export function lastReasoningLine(text: string): ReasoningLine | null {
  const lines = text.replace(/\r\n?/g, '\n').split('\n');
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = (lines[i] ?? '').trim();
    if (line.length > 0) return { key: String(i), text: line };
  }
  return null;
}

/** 思考时长秒数（参照 Zkn：`max(1, ceil(durationMs / 1000))`）；时长未知返回 undefined。 */
export function reasoningSeconds(durationMs: number | undefined): number | undefined {
  if (durationMs === undefined || !Number.isFinite(durationMs)) return undefined;
  return Math.max(1, Math.ceil(durationMs / 1000));
}

/**
 * 思考时长文案（参照 chat.reasoning.durationSeconds / durationFewSeconds）：
 * 已知 → 「持续了 N 秒」；未知 → 「持续了几秒」（"思考 持续了几秒"）。
 */
export function reasoningDurationText(durationMs: number | undefined): string {
  const seconds = reasoningSeconds(durationMs);
  return seconds === undefined ? '持续了几秒' : `持续了 ${seconds} 秒`;
}

/** 回放思考时长估算上限：超过视为不可信间隔（审批等待 / 用户离开），落「持续了几秒」。 */
export const REASONING_ESTIMATE_MAX_MS = 10 * 60 * 1000;

/**
 * 回放思考时长估算：思考自上一步结束（上一落库行 createdAt）起算、到本次模型
 * 响应落库（思考行 createdAt）止——落库行时间戳是响应完成时刻，该差值即模型
 * 本步的思考 + 生成耗时。任一端缺失 / 解析失败 / 非正 / 超上限 → undefined
 * （时长未知，不硬造数字）。
 */
export function estimateReasoningMs(
  fromIso: string | null | undefined,
  toIso: string | null | undefined,
): number | undefined {
  if (!fromIso || !toIso) return undefined;
  const from = Date.parse(fromIso);
  const to = Date.parse(toIso);
  if (!Number.isFinite(from) || !Number.isFinite(to)) return undefined;
  const ms = to - from;
  if (!(ms > 0) || ms > REASONING_ESTIMATE_MAX_MS) return undefined;
  return ms;
}
