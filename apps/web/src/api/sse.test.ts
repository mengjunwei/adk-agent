import { describe, expect, it, vi } from 'vitest';
import { consumeSseStream, parseSseBlock, SseHttpError } from '@/api/sse';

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

  it('json 通道存在时以 POST + JSON body + Content-Type 发送（run 端点形态）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(sseResponse([]));
    await consumeSseStream(fetchImpl, '/api/sessions/s-1/run', {
      json: { messages: [{ role: 'user', text: '你好' }] },
      onEvent: () => undefined,
    });
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/sessions/s-1/run');
    expect(init.method).toBe('POST');
    expect(init.body).toBe(JSON.stringify({ messages: [{ role: 'user', text: '你好' }] }));
    const headers = init.headers as Record<string, string>;
    expect(headers['Content-Type']).toBe('application/json');
    expect(headers['Accept']).toBe('text/event-stream');
  });

  it('缺省（无 json 通道）保持 GET 且不带 body', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(sseResponse([]));
    await consumeSseStream(fetchImpl, '/api/x', { onEvent: () => undefined });
    const [, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(init.method).toBe('GET');
    expect(init.body).toBeUndefined();
    expect((init.headers as Record<string, string>)['Accept']).toBe('text/event-stream');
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

  it('非 2xx 非 JSON 响应体归一 SseHttpError：落 9001 兜底信封', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(sseResponse(['x'], 500));
    const err = await consumeSseStream(fetchImpl, '/api/x', {
      onEvent: () => undefined,
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(SseHttpError);
    if (err instanceof SseHttpError) {
      expect(err.status).toBe(500);
      expect(err.envelope.code).toBe(9001);
      expect(err.envelope.message).toBe('SSE 连接失败：HTTP 500');
      expect(err.envelope.detail).toBeNull();
      expect(err.envelope.traceId).toBe('');
    }
  });

  it('非 2xx 合法错误信封透传 code/message/traceId（与 REST 错误形态统一）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":2001,"message":"未认证","detail":null,"traceId":"t-9"}', {
        status: 401,
      }),
    );
    const err = await consumeSseStream(fetchImpl, '/api/x', {
      onEvent: () => undefined,
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(SseHttpError);
    if (err instanceof SseHttpError) {
      expect(err.status).toBe(401);
      expect(err.envelope.code).toBe(2001);
      expect(err.envelope.message).toBe('未认证');
      expect(err.envelope.traceId).toBe('t-9');
    }
  });

  it('中断收窄：挂起 read 以 AbortError 拒绝时视为正常结束不外抛', async () => {
    // 模拟 abort 后 fetch 实现让挂起 read 以 DOMException('AbortError') 拒绝
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response(
        new ReadableStream<Uint8Array>({
          start(controller) {
            controller.error(new DOMException('The operation was aborted.', 'AbortError'));
          },
        }),
        { status: 200 },
      ),
    );
    const controller = new AbortController();
    await expect(
      consumeSseStream(fetchImpl, '/api/x', {
        signal: controller.signal,
        onEvent: () => undefined,
      }),
    ).resolves.toBeUndefined();
  });

  it('中断收窄：读取过程中非 abort 类错误照抛（不被吞掉）', async () => {
    const encoder = new TextEncoder();
    let errored = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(encoder.encode('event: text_delta\ndata: {"delta":"A"}\n\n'));
      },
      pull(controller) {
        if (!errored) {
          errored = true;
          controller.error(new TypeError('网络中断'));
        }
      },
    });
    const fetchImpl = vi.fn().mockResolvedValue(new Response(stream, { status: 200 }));
    const controller = new AbortController();
    await expect(
      consumeSseStream(fetchImpl, '/api/x', {
        signal: controller.signal,
        onEvent: () => undefined,
      }),
    ).rejects.toThrow('网络中断');
  });
});
