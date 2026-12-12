// REST 统一信封 {code, message, data} 的解包器与 401 refresh 轮换重试。
import { consumeSseStream, SseHttpError, type SseMessage } from '@/api/sse';
import type { AskAnswerRequest, Envelope, ErrorEnvelope, SseEvent, TokenPair, UploadAck } from '@/api/types';
import type {
  AccountDto,
  MemberDto,
  PermItemDto,
  RoleDto,
  TeamDto,
  TenantDto,
} from '@/api/types/org';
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

  // ---- 组织与权限域（A1 Task 5.1/5.2）----

  /**
   * GET /api/auth/me：原始 JSON（形状随后端演进——MeDto 或 phase3 旧形状），
   * 解析与降级归一在 meStore.parseMe，client 层不判形状。
   */
  getMe(): Promise<unknown> {
    return this.httpFetch('/api/auth/me');
  }

  // 平台域。路径契约出入：main 现状为 /api/tenants、/api/users（routes/admin.rs
  // 过渡实现）；计划 §5 路由表为 /api/platform/tenants、/api/platform/users
  //（后端 Task 4.4 路由重组后改路径，此处 TODO 跟随）。
  listTenants(): Promise<TenantDto[]> {
    return this.httpFetch('/api/tenants');
  }

  /** 建租户：现端点 body 仅 {name}（首个管理员由成员端点指派，计划 §5.2 的
   * adminUsername/adminPassword 形状待后端 Task 4.4，TODO 跟随）。 */
  createTenant(name: string): Promise<{ id: string }> {
    return this.httpFetch('/api/tenants', { json: { name } });
  }

  listAccounts(): Promise<AccountDto[]> {
    return this.httpFetch('/api/users');
  }

  /** 建号即加入本租户（挂 tenant_member 基础角色；后端 create_user 语义）。 */
  createAccount(body: { username: string; password: string; displayName?: string }): Promise<{ id: string }> {
    return this.httpFetch('/api/users', { json: body });
  }

  /** 账号更新（停用/启用、重置密码、平台管理员切换）：计划 §5.2 PATCH /api/platform/users/{id}
   * 形状——main 现状无此端点（users 全局化 Task 4.1 路由后上线），先落 client 契约。 */
  updateAccount(
    userId: string,
    patch: { displayName?: string; password?: string; platformAdmin?: boolean; disabled?: boolean },
  ): Promise<void> {
    return this.httpFetch(`/api/users/${userId}`, { method: 'PATCH', json: patch });
  }

  // 租户域（/api/tenants/{tenantId}/...：计划 §5.2 形状——端点待后端 Task 4.4，
  // 页面以可读错误呈现 404/403）。

  listTeams(tenantId: string): Promise<TeamDto[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/teams`);
  }

  createTeam(tenantId: string, name: string): Promise<TeamDto> {
    return this.httpFetch(`/api/tenants/${tenantId}/teams`, { json: { name } });
  }

  updateTeam(tenantId: string, teamId: string, patch: { name?: string; archived?: boolean }): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/teams/${teamId}`, { method: 'PATCH', json: patch });
  }

  listTenantMembers(tenantId: string): Promise<MemberDto[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/members`);
  }

  /** 添加租户成员：roleCode 必填；username 不存在则建号（此时 password 必填，计划 §5.2）。 */
  addTenantMember(
    tenantId: string,
    body: { username: string; roleCode: string; password?: string; displayName?: string },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/members`, { json: body });
  }

  /** 改角色（最后一个租户管理员降级被拒 4701）。 */
  updateTenantMemberRole(tenantId: string, userId: string, roleCode: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/members/${userId}`, {
      method: 'PATCH',
      json: { roleCode },
    });
  }

  removeTenantMember(tenantId: string, userId: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/members/${userId}`, { method: 'DELETE', json: {} });
  }

  // 角色域。路径契约出入：main 现状为 /api/roles（请求租户上下文）；计划 §5
  // 为 /api/tenants/{tenantId}/roles——后端 Task 4.4 重组后跟随。

  listRoles(): Promise<RoleDto[]> {
    return this.httpFetch('/api/roles');
  }

  /** 建角色：现端点仅消费 {code}（name/scope/perms 计划形状随 PATCH 上线一起启用，
   * serde 忽略未知字段不报错，前端按计划契约发全量）。 */
  createRole(body: {
    code: string;
    name?: string;
    scope?: number;
    menuPerms?: string[];
    resourcePerms?: string[];
  }): Promise<RoleDto> {
    return this.httpFetch('/api/roles', { json: body });
  }

  /** 角色更新（名称/权限集）：main 现状无此端点（"随路由重组上线"），先落契约。 */
  updateRole(
    roleId: string,
    patch: { name?: string; menuPerms?: string[]; resourcePerms?: string[] },
  ): Promise<void> {
    return this.httpFetch(`/api/roles/${roleId}`, { method: 'PATCH', json: patch });
  }

  /** 删角色：内置角色拒删 4702、被成员引用拒删 4703。 */
  deleteRole(roleId: string): Promise<void> {
    return this.httpFetch(`/api/roles/${roleId}`, { method: 'DELETE', json: {} });
  }

  /** 权限码树（登录即可读）：角色编辑的码勾选数据源。 */
  getPermTree(): Promise<PermItemDto[]> {
    return this.httpFetch('/api/perm-tree');
  }

  // 团队域（/api/teams/{teamId}/members：计划 §5.2 形状——端点待后端 Task 4.4）。

  listTeamMembers(teamId: string): Promise<MemberDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/members`);
  }

  /** 添加团队成员：只能添加本租户已有成员（否则 4705），roleId 必填。 */
  addTeamMember(teamId: string, body: { userId: string; roleId: string }): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/members`, { json: body });
  }

  updateTeamMemberRole(teamId: string, userId: string, roleId: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/members/${userId}`, {
      method: 'PATCH',
      json: { roleId },
    });
  }

  removeTeamMember(teamId: string, userId: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/members/${userId}`, { method: 'DELETE', json: {} });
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
