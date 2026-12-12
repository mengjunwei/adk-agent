// REST 统一信封 {code, message, data} 的解包器与 401 refresh 轮换重试。
import { consumeSseStream, SseHttpError, type SseMessage } from '@/api/sse';
import type { AskAnswerRequest, Envelope, ErrorEnvelope, SseEvent, TokenPair, UploadAck } from '@/api/types';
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

/**
 * refresh 单飞锁（模块级）：首个 401 发起 refresh 并缓存 Promise，并发 401 共享同一 Promise。
 * 轮换式服务端作废旧 refresh token——若无锁，并行请求各自独立 refresh，首个成功后其余携旧
 * token 的请求全部失败，其失败分支 clear() 会把刚轮换的新 token 清掉 → 全量意外登出。
 */
let refreshInFlight: Promise<boolean> | null = null;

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
      .catch(() => null)
      .then((raw): Envelope<unknown> => {
        // 信封健壮性：非对象、code 非 number（如误入的 HTML/伪信封）统一归一 9001 内部错误信封；
        // message 非 string 时兜空串（防 Error message 运行时为 undefined）
        if (
          raw === null ||
          typeof raw !== 'object' ||
          typeof (raw as { code?: unknown }).code !== 'number'
        ) {
          return { code: 9001, message: '响应信封不合法', data: null };
        }
        const env = raw as Envelope<unknown>;
        return typeof env.message === 'string' ? env : { ...env, message: '' };
      });
  }

  /** refresh 单飞入口：并发 401 共享同一轮换 Promise，finally 释放锁。 */
  private refresh(): Promise<boolean> {
    refreshInFlight ??= this.doRefresh().finally(() => {
      refreshInFlight = null;
    });
    return refreshInFlight;
  }

  /** refresh 轮换：成功保存新 token 对返回 true；凭证被拒则清空 token 返回 false。 */
  private async doRefresh(): Promise<boolean> {
    const refreshToken = tokenStore.refreshToken;
    if (!refreshToken) return false;
    let res: Response;
    try {
      res = await this.doFetch('/api/auth/refresh', { json: { refreshToken }, auth: false }, null);
    } catch {
      // 网络异常归一 9001 INTERNAL ApiError：网络故障不等于凭证失效，不清 token
      throw new ApiError({ code: 9001, message: '刷新令牌请求失败', detail: null, traceId: '' }, 0);
    }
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

  /**
   * SSE 流式请求：json 通道透传（存在时 sse 层切 POST + JSON body，对齐服务端
   * POST /run）；event: 行映射 SseEvent.type。非 2xx 经 SseHttpError 归一转
   * ApiError 抛出，调用方错误形态与 REST 统一。
   */
  async sseFetch(path: string, opts: ApiSseOptions): Promise<void> {
    const token = tokenStore.accessToken;
    const headers: Record<string, string> = { Accept: 'text/event-stream' };
    if (token) headers['Authorization'] = `Bearer ${token}`;
    try {
      await consumeSseStream(this.fetchImpl, this.opts.baseURL + path, {
        json: opts.json,
        headers,
        signal: opts.signal,
        onEvent: (msg: SseMessage) => {
          const event = this.decodeSse(msg);
          if (event) opts.onEvent(event);
        },
      });
    } catch (err) {
      if (err instanceof SseHttpError) throw new ApiError(err.envelope, err.status);
      throw err;
    }
  }

  /**
   * ask_user 文本回答回填（goal P2）：POST /api/ask-answer——运行中文本通道优先
   * （answer_tx oneshot）+ 停靠轮回填兜底；approvalId 双寻址（SSE functionCallId
   * 优先，UUID request_id 回落）。run 已结束/条目已清场等场景后端落 200+4101
   * 幂等回执，经 httpFetch 按 code!=0 归一 ApiError 抛出（调用方按幂等语义处理）。
   */
  async askAnswer(approvalId: string, answer: string): Promise<void> {
    const body: AskAnswerRequest = { approvalId, answer };
    await this.httpFetch('/api/ask-answer', { json: body });
  }

  /**
   * 附件上传（multipart）：POST /api/uploads——字段名固定 file（服务端 uploads.rs
   * 只认 name=file 字段），Bearer 走 httpFetch 统一链（401 refresh 单飞复用）。
   * FormData 不可手动设 Content-Type（boundary 由浏览器生成），doFetch 仅在
   * init.json 存在时补 JSON 头，此处天然不冲突。返回 wire::dto::UploadAck
   * {id, kind(1图/2文档/3文件), mime, size, digest}，id 供 run 请求 attachments 引用。
   */
  async upload(file: File): Promise<UploadAck> {
    const form = new FormData();
    form.append('file', file, file.name);
    return this.httpFetch<UploadAck>('/api/uploads', { method: 'POST', body: form });
  }

  /**
   * 退出登录（B2 修复）：吊销服务端 refresh token——POST /api/auth/logout 请求体
   * 携带 tokenStore 当前 refreshToken（后端 RefreshBody.refreshToken 必填，缺省 422）。
   * 专用方法而非 httpFetch：accessToken 过期触发 401 轮换后，轮换已作废旧 refresh
   * token，重发请求体必须取轮换后的最新值——httpFetch 固定 init 重放做不到，此处
   * 每次发送重新组装请求体。本地无 refreshToken 时静默返回（无可吊销会话）。
   */
  async logout(): Promise<void> {
    if (!tokenStore.refreshToken) return;
    const send = (): Promise<Response> =>
      this.doFetch(
        '/api/auth/logout',
        { json: { refreshToken: tokenStore.refreshToken } },
        tokenStore.accessToken,
      );
    let res = await send();
    if (res.status === 401 && (await this.refresh())) {
      // 轮换成功后旧 refresh token 已作废，用轮换后的最新值重发吊销请求
      res = await send();
    }
    const body = (await this.toEnvelope(res)) as Envelope<unknown> &
      Partial<Pick<ErrorEnvelope, 'detail' | 'traceId'>>;
    if (!res.ok || body.code !== 0) {
      throw new ApiError(
        {
          code: body.code,
          message: body.message,
          detail: body.detail ?? null,
          traceId: body.traceId ?? '',
        },
        res.status,
      );
    }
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
