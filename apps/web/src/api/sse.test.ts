import { describe, expect, it, vi } from 'vitest';
import { consumeSseStream, parseSseBlock } from '@/api/sse';

function streamOf(chunks: string[]): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder();
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const c of chunks) controller.enqueue(encoder.encode(c));
      controller.close();
    },
  });
}

function sseResponse(chunks: string[], status = 200): Response {
  return new Response(streamOf(chunks), {
    status,
    headers: { 'Content-Type': 'text/event-stream' },
  });
}

type SseMessageLike = { event: string; data: string };

function collect(msgs: SseMessageLike[]): (m: SseMessageLike) => void {
  return (m: SseMessageLike) => msgs.push(m);
}

describe('parseSseBlock', () => {
  it('解析 event 与 data 行', () => {
    const msg = parseSseBlock('event: text_delta\ndata: {"delta":"你好"}');
    expect(msg?.event).toBe('text_delta');
    expect(msg?.data).toBe('{"delta":"你好"}');
  });

  it('多行 data 以换行拼接，忽略注释行，容忍 CRLF', () => {
    const msg = parseSseBlock(': heartbeat\r\nevent: run_error\r\ndata: {"a":1}\r\ndata: 续行');
    expect(msg?.event).toBe('run_error');
    expect(msg?.data).toBe('{"a":1}\n续行');
  });

  it('无 data 行返回 null（注释/心跳块）', () => {
    expect(parseSseBlock(': ping')).toBeNull();
  });
});

describe('consumeSseStream', () => {
  it('跨 chunk 拆开的事件体正确拼接并逐事件派发', async () => {
    const msgs: SseMessageLike[] = [];
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(
        sseResponse([
          'event: text_delta\nda',
          'ta: {"delta":"A"}\n\nevent: run_finished\ndata: {}\n\n',
        ]),
      );
    await consumeSseStream(fetchImpl, '/api/x', { onEvent: collect(msgs) });
    expect(msgs.length).toBe(2);
    expect(msgs[0]?.event).toBe('text_delta');
    expect(msgs[0]?.data).toBe('{"delta":"A"}');
    expect(msgs[1]?.event).toBe('run_finished');
  });

  it('流尾无空行结尾的残余块也会派发', async () => {
    const msgs: SseMessageLike[] = [];
    const fetchImpl = vi
      .fn()
      .mockResolvedValue(sseResponse(['event: text_delta\ndata: {"delta":"尾块"}']));
    await consumeSseStream(fetchImpl, '/api/x', { onEvent: collect(msgs) });
    expect(msgs.length).toBe(1);
    expect(msgs[0]?.data).toBe('{"delta":"尾块"}');
  });

  it('AbortSignal 中断后不再派发且正常返回', async () => {
    const msgs: SseMessageLike[] = [];
    const controller = new AbortController();
    const endless = new ReadableStream<Uint8Array>({
      start(controller_) {
        const encoder = new TextEncoder();
        controller_.enqueue(encoder.encode('event: text_delta\ndata: {"delta":"x"}\n\n'));
        // 不 close：模拟长连接，靠 abort 结束
      },
    });
    const fetchImpl = vi.fn().mockResolvedValue(new Response(endless, { status: 200 }));
    const p = consumeSseStream(fetchImpl, '/api/x', {
      signal: controller.signal,
      onEvent: collect(msgs),
    });
    controller.abort();
    await expect(p).resolves.toBeUndefined();
    expect(msgs.length).toBe(1);
  });

  it('非 2xx 响应抛错', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(sseResponse(['x'], 500));
    await expect(
      consumeSseStream(fetchImpl, '/api/x', { onEvent: () => undefined }),
    ).rejects.toThrow('SSE 连接失败');
  });
});
