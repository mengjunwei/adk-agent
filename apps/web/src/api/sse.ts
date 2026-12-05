// 手写 SSE 流解析器：按 event:/data: 行解析（设计 §4.1 SSE 鉴权定稿——
// 不用原生 EventSource，fetch 流式消费以携带 Authorization header）。
export interface SseMessage {
  event: string;
  data: string;
}

export interface SseOptions {
  signal?: AbortSignal;
  headers?: Record<string, string>;
  onEvent: (msg: SseMessage) => void;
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
  const res = await fetchImpl(url, {
    method: 'GET',
    headers: { Accept: 'text/event-stream', ...opts.headers },
    signal: opts.signal,
  });
  if (!res.ok || !res.body) throw new Error(`SSE 连接失败：HTTP ${res.status}`);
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
    // 中断导致的读取失败（AbortError / 流被取消）视为正常结束，不向外抛错
    if (opts.signal?.aborted) return;
    throw err;
  } finally {
    opts.signal?.removeEventListener('abort', onAbort);
  }
}
