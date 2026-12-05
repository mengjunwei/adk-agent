// REST 统一信封 {code, message, data} 的解包器与 401 refresh 轮换重试。
import { consumeSseStream, type SseMessage } from '@/api/sse';
import type { Envelope, ErrorEnvelope, SseEvent, TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

/** SSE 流式请求选项：onEvent 收到的是 wire 判别联合 SseEvent（event 行映射 type）。 */
export type ApiSseOptions = {
  json?: unknown;
  signal?: AbortSignal;
  onEvent: (event: SseEvent) => void;
};

export type HttpFetchInit = RequestInit & {
  /** 请求体 JSON（自动序列化并补 Content-Type） */
  json?: unknown;
  /** 是否携带 Bearer（默认 true；login/refresh 自身由内部强制关闭防死循环） */
  auth?: boolean;
};

export class ApiError extends Error {
  constructor(
    public readonly envelope: ErrorEnvelope,
    public readonly status: number,
  ) {
    super(envelope.message);
    this.name = 'ApiError';
  }
}

const NO_AUTH_PATHS = new Set(['/api/auth/login', '/api/auth/refresh']);

export class ApiClient {
  private readonly fetchImpl: typeof fetch;

  constructor(private readonly opts: { baseURL: string; fetchImpl?: typeof fetch }) {
    this.fetchImpl = opts.fetchImpl ?? globalThis.fetch.bind(globalThis);
  }

  get baseURL(): string {
    return this.opts.baseURL;
  }

  private buildHeaders(init: HttpFetchInit, token: string | null): Record<string, string> {
    const headers: Record<string, string> = {};
    const raw = init.headers;
    if (raw instanceof Headers) {
      raw.forEach((v, k) => {
        headers[k] = v;
      });
    } else if (Array.isArray(raw)) {
      for (const [k, v] of raw) if (typeof k === 'string' && typeof v === 'string') headers[k] = v;
    } else if (raw) {
      Object.assign(headers, raw);
    }
    if (init.json !== undefined)
      headers['Content-Type'] = headers['Content-Type'] ?? 'application/json';
    if (token && (init.auth ?? true)) headers['Authorization'] = `Bearer ${token}`;
    return headers;
  }

  private async doFetch(
    path: string,
    init: HttpFetchInit,
    token: string | null,
  ): Promise<Response> {
    const auth = init.auth ?? !NO_AUTH_PATHS.has(path);
    return this.fetchImpl(this.opts.baseURL + path, {
      ...init,
      method: init.method ?? (init.json !== undefined ? 'POST' : 'GET'),
      headers: this.buildHeaders({ ...init, auth }, auth ? token : null),
      body: init.json !== undefined ? JSON.stringify(init.json) : init.body,
    });
  }

  private toEnvelope(res: Response): Promise<Envelope<unknown>> {
    return res
      .json()
      .catch(() => ({ code: 9001, message: '响应不是合法 JSON' }) as Envelope<unknown>);
  }

  /** refresh 轮换：成功返回 true 并更新 tokenStore；失败清空 token 返回 false。 */
  private async refresh(): Promise<boolean> {
    const refreshToken = tokenStore.refreshToken;
    if (!refreshToken) return false;
    const res = await this.doFetch(
      '/api/auth/refresh',
      { json: { refreshToken }, auth: false },
      null,
    );
    const body = (await this.toEnvelope(res)) as Envelope<TokenPair | null>;
    if (!res.ok || body.code !== 0 || !body.data) {
      tokenStore.clear();
      return false;
    }
    tokenStore.save(body.data.accessToken, body.data.refreshToken);
    return true;
  }

  async httpFetch<T>(path: string, init: HttpFetchInit = {}): Promise<T> {
    let res = await this.doFetch(path, init, tokenStore.accessToken);
    // 401 且非登录/refresh 自身 → 轮换一次并重放（仅一次，防循环）
    if (res.status === 401 && !NO_AUTH_PATHS.has(path) && tokenStore.refreshToken) {
      if (await this.refresh()) {
        res = await this.doFetch(path, init, tokenStore.accessToken);
      }
    }
    // wire Envelope<T> 仅含 {code,message,data}；错误响应按 ErrorEnvelope 形态可能附加
    // detail/traceId 字段，此处以可选字段兼容读取（ts-rs 生成物无这两个键时取回退值）。
    const body = (await this.toEnvelope(res)) as Envelope<T> &
      Partial<Pick<ErrorEnvelope, 'detail' | 'traceId'>>;
    if (!res.ok || body.code !== 0) {
      const envelope: ErrorEnvelope = {
        code: body.code,
        message: body.message,
        detail: body.detail ?? null,
        traceId: body.traceId ?? '',
      };
      throw new ApiError(envelope, res.status);
    }
    return body.data as T;
  }

  /** POST SSE 流：event: 行映射为 SseEvent.type，data: JSON 反序列化为其余字段。 */
  async sseFetch(path: string, opts: ApiSseOptions): Promise<void> {
    const token = tokenStore.accessToken;
    const headers: Record<string, string> = { Accept: 'text/event-stream' };
    if (opts.json !== undefined) headers['Content-Type'] = 'application/json';
    if (token) headers['Authorization'] = `Bearer ${token}`;
    await consumeSseStream(this.fetchImpl, this.opts.baseURL + path, {
      headers,
      signal: opts.signal,
      onEvent: (msg: SseMessage) => {
        const event = this.decodeSse(msg);
        if (event) opts.onEvent(event);
      },
    });
  }

  private decodeSse(msg: SseMessage): SseEvent | null {
    try {
      const payload = JSON.parse(msg.data) as Record<string, unknown>;
      return { type: msg.event, ...payload } as SseEvent;
    } catch {
      // data 非合法 JSON（保活注释等）：静默丢弃
      return null;
    }
  }
}
