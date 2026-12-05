// 手写 SSE 流解析器：按 event:/data: 行解析（设计 §4.1 SSE 鉴权定稿——
// 不用原生 EventSource，fetch 流式消费以携带 Authorization header）。
import type { ErrorEnvelope } from '@/api/types';

export interface SseMessage {
  event: string;
  data: string;
}

export interface SseOptions {
  /** 请求体 JSON：存在时切换 POST + application/json（run 端点为 axum Json<RunRequest>），缺省保持 GET */
  json?: unknown;
  signal?: AbortSignal;
  headers?: Record<string, string>;
  onEvent: (msg: SseMessage) => void;
}

/**
 * SSE 非 2xx 归一错误：携带与 REST 一致的 ErrorEnvelope 信封与 HTTP 状态码。
 * 定义在本层（而非 client）以避免 sse→client 循环依赖；client.sseFetch 捕获后
 * 转成 ApiError 向外抛出，调用方拿到的错误形态与 REST 统一。
 */
export class SseHttpError extends Error {
  constructor(
    public readonly envelope: ErrorEnvelope,
    public readonly status: number,
  ) {
    super(envelope.message);
    this.name = 'SseHttpError';
  }
}

/**
 * 非 2xx 响应体 → 错误信封：与 client.toEnvelope 同款健壮性读取——非对象 /
 * code 非 number（误入的 HTML、伪信封）统一落 9001 兜底信封，message 保留
 * HTTP 状态线索便于排查；合法信封则透传 code/message/detail/traceId。
 */
async function toErrorEnvelope(res: Response): Promise<ErrorEnvelope> {
  const fallbackMessage = `SSE 连接失败：HTTP ${res.status}`;
  const raw: unknown = await res.json().catch(() => null);
  if (
    raw === null ||
    typeof raw !== 'object' ||
    typeof (raw as { code?: unknown }).code !== 'number'
  ) {
    return { code: 9001, message: fallbackMessage, detail: null, traceId: '' };
  }
  const env = raw as { code: number; message?: unknown; detail?: unknown; traceId?: unknown };
  return {
    code: env.code,
    message: typeof env.message === 'string' ? env.message : fallbackMessage,
    detail: (env.detail ?? null) as ErrorEnvelope['detail'],
    traceId: typeof env.traceId === 'string' ? env.traceId : '',
  };
}

/** 中断判定：fetch 取消时挂起 read 以 AbortError（DOMException 或同名 Error）拒绝。 */
function isAbortError(err: unknown): boolean {
  return (err as { name?: unknown } | null)?.name === 'AbortError';
}

/** 解析一个不含分隔空行的事件块；无 data 行（纯注释/心跳）返回 null。 */
export function parseSseBlock(block: string): SseMessage | null {
  let event = 'message';
  const dataLines: string[] = [];
  for (const rawLine of block.split('\n')) {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line.length === 0 || line.startsWith(':')) continue; // 空行不出现于块内；: 开头为注释
    const colon = line.indexOf(':');
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1); // 冒号后仅一个可选空格
    if (field === 'event') event = value;
    else if (field === 'data') dataLines.push(value);
  }
  if (dataLines.length === 0) return null;
  return { event, data: dataLines.join('\n') };
}

/** 找最靠前的事件分隔符（\n\n 或 \r\n\r\n），返回 [绝对下标, 长度]；无则 null。 */
function findSeparator(buffer: string): [number, number] | null {
  const lf = buffer.indexOf('\n\n');
  const lfStart = lf === -1 ? -1 : buffer.lastIndexOf('\r', lf) === lf - 1 ? lf - 1 : lf;
  // \r\n\r\n 与 \n\n 分隔长度不同（4 vs 2），取两者中更靠前者；
  // 块内行尾 \r 由 parseSseBlock 统一剥离，此处只关心分隔符本身。
  const crlf = buffer.indexOf('\r\n\r\n');
  const candidates: Array<[number, number]> = [];
  if (lf !== -1) candidates.push([lfStart, lf - lfStart + 2]);
  if (crlf !== -1) candidates.push([crlf, 4]);
  if (candidates.length === 0) return null;
  candidates.sort((a, b) => a[0] - b[0]);
  const first = candidates[0];
  return first ? [first[0], first[1]] : null;
}

export async function consumeSseStream(
  fetchImpl: typeof fetch,
  url: string,
  opts: SseOptions,
): Promise<void> {
  const headers: Record<string, string> = { Accept: 'text/event-stream', ...opts.headers };
  // json 通道存在 → POST + 请求体（服务端唯一 SSE 端点 POST /run 要求 JSON body），
  // 缺省保持 GET（通用 SSE 订阅形态）
  const method = opts.json !== undefined ? 'POST' : 'GET';
  if (opts.json !== undefined)
    headers['Content-Type'] = headers['Content-Type'] ?? 'application/json';
  const res = await fetchImpl(url, {
    method,
    headers,
    body: opts.json !== undefined ? JSON.stringify(opts.json) : undefined,
    signal: opts.signal,
  });
  if (!res.ok || !res.body) {
    // 非 2xx 归一信封错误（错误形态与 REST 统一），上层转 ApiError
    throw new SseHttpError(await toErrorEnvelope(res), res.status);
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder('utf-8');
  let buffer = '';
  // abort 时主动取消底层流：真实 fetch 场景下挂起的 read() 会以 AbortError 拒绝
  const onAbort = (): void => {
    void reader.cancel().catch(() => undefined);
  };
  opts.signal?.addEventListener('abort', onAbort);
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      for (;;) {
        const sep = findSeparator(buffer);
        if (!sep) break;
        const [index, len] = sep;
        const block = buffer.slice(0, index);
        buffer = buffer.slice(index + len);
        const msg = parseSseBlock(block);
        if (msg) opts.onEvent(msg);
      }
      // 当前批次派发完毕后再响应中断（保证已到达数据的事件完整派发一次）
      if (opts.signal?.aborted) return;
    }
    buffer += decoder.decode();
    if (opts.signal?.aborted) return; // 中断后不再派发流尾残余
    const tail = parseSseBlock(buffer);
    if (tail) opts.onEvent(tail);
  } catch (err) {
    // 中断收窄：仅吞 abort 类错误（signal 中断使挂起 read 以 AbortError 拒绝），
    // 其余错误（真实网络故障等）照抛，防止中断路径掩盖真实异常
    if (isAbortError(err)) return;
    throw err;
  } finally {
    opts.signal?.removeEventListener('abort', onAbort);
  }
}
