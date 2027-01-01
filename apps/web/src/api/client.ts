// REST 统一信封 {code, message, data} 的解包器与 401 refresh 轮换重试。
import { consumeSseStream, SseHttpError, type SseMessage } from '@/api/sse';
import type {
  AccountDto,
  AskAnswerRequest,
  AttachmentDto,
  Envelope,
  ErrorEnvelope,
  GrantDto,
  GrantEntry,
  McpServerDto,
  McpServerUpsert,
  PluginDto,
  ApprovalRuleRow,
  AuditLogRow,
  DirectoryUserRow,
  MemberDto,
  ScheduleRow,
  ShellRuleRow,
  TenantMemberRow,
  ModelDto,
  ModelUpsert,
  Page,
  PermItemDto,
  ProbeResult,
  SessionDto,
  ProjectDto,
  ProviderDto,
  ProviderUpsert,
  ResourceGrantBody,
  VisibilityBody,
  RoleDto,
  SkillDto,
  SseEvent,
  TeamDto,
  TenantDto,
  TokenPair,
  UploadAck,
} from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';
import { noteDeadScope } from '@/auth/meStore';

/** SSE 流式请求选项：onEvent 收到的是 wire 判别联合 SseEvent（event 行映射 type）。 */
export type ApiSseOptions = {
  json?: unknown;
  signal?: AbortSignal;
  onEvent: (event: SseEvent) => void;
};

/** 插件压缩包安装回执（后端 /api/teams/{team_id}/plugins/upload data 载荷）。 */
export type PluginInstallOutcome = {
  id: string;
  name: string;
  version: string;
  displayName: string;
  sourceFormat: string;
  skillsCount: number;
  mcpCount: number;
  hasMcp: boolean;
  replaced?: boolean;
  skills?: Array<{ id: string; slug: string; displayName: string }>;
  mcpServers?: Array<{
    id: string;
    slug: string;
    transport: number;
    command?: string | null;
    baseUrl?: string | null;
  }>;
};

export type HttpFetchInit = RequestInit & {
  /** 请求体 JSON（自动序列化并补 Content-Type） */
  json?: unknown;
  /** 是否携带 Bearer（默认 true；login/refresh 自身由内部强制关闭防死循环） */
  auth?: boolean;
};

/** 库页附件列表查询（item 316 G7 F-3，GET /api/attachments）：query 按后端契约
 * snake_case 序列化（session_id），仅传有值字段。scope 缺省=全量（省略参数）。 */
export interface ListAttachmentsQuery {
  /** 可见范围筛选：mine=我的 / shared=协作 / all（或省略）=全部 */
  scope?: 'mine' | 'shared' | 'all';
  /** attachments.kind：1 图片 / 2 文档 / 3 文件 */
  kind?: number;
  /** 来源类型：0..4 */
  origin?: number;
  /** 绑定会话精确过滤（uuid）或 'none'（未关联） */
  session_id?: string;
  /** 文件名关键词 */
  q?: string;
  /** 游标 "<rfc3339>|<uuid>" */
  before?: string;
  limit?: number;
}

/** 会话附件列表查询（GET /api/sessions/{id}/attachments）：无 session_id/scope。 */
export type ListSessionAttachmentsQuery = Omit<ListAttachmentsQuery, 'session_id' | 'scope'>;

/** 附件列表 query → query string（snake_case；undefined/空串省略）。 */
function attachmentQueryString(query: ListAttachmentsQuery): string {
  const p = new URLSearchParams();
  if (query.scope) p.set('scope', query.scope);
  if (query.kind !== undefined) p.set('kind', String(query.kind));
  if (query.origin !== undefined) p.set('origin', String(query.origin));
  if (query.session_id) p.set('session_id', query.session_id);
  if (query.q) p.set('q', query.q);
  if (query.before) p.set('before', query.before);
  if (query.limit !== undefined) p.set('limit', String(query.limit));
  const qs = p.toString();
  return qs ? `?${qs}` : '';
}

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

// ---- 死租户防护（批③缺陷配套）：成员侧端点 404+3002 的中央响应链自愈 ----
//
// 所属租户被停用/删除后，成员侧租户/团队/会话域端点统一返回 HTTP 404 + code=3002
// （防探测合并语义，无新码）。命中后交 meStore.noteDeadScope 自愈：即时清死 id 的
// adk.last* 缓存键 + 防抖（一次风暴一次）重拉 /me——死租户已从 me 投影消失，刷新
// 即收敛（item 45 FE-6 起无 currentTeam/currentTenant 语境可回落）。原请求不重试
// （重试只会再次 404），错误照常以 ApiError 抛给调用方呈现。
// 注：client→meStore 为模块环（meStore→context→client），两侧引用均为运行时延迟
// 调用（提升函数声明/钩子体内引用），ESM 求值序安全；直连而非桥接，避免装配遗漏。
const DEAD_SCOPE_STATUS = 404;
const DEAD_SCOPE_CODE = 3002;

/** 从成员域路径提取死 id（/api/teams/{id}/... 、/api/tenants/{id}/...）；聚合端点
 * （/api/sessions 等）路径无 id 返回 null（仅刷 /me；orgCtx 已随 FE-6 退役）。
 * 路径 id 由前端以原始值拼入（无 encode），与 localStorage 存储值直接全等比对。 */
function deadScopeIdOf(path: string): string | null {
  const m = /\/api\/(?:teams|tenants)\/([^/?#]+)/.exec(path);
  return m?.[1] ?? null;
}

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
      if (res.status === DEAD_SCOPE_STATUS && body.code === DEAD_SCOPE_CODE) {
        noteDeadScope(this, deadScopeIdOf(path));
      }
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
      if (err instanceof SseHttpError) {
        // SSE 同款死租户防护（会话域 run 流同受停用/删除影响）
        if (err.status === DEAD_SCOPE_STATUS && err.envelope.code === DEAD_SCOPE_CODE) {
          noteDeadScope(this, deadScopeIdOf(path));
        }
        throw new ApiError(err.envelope, err.status);
      }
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
   * 附件上传（multipart）：POST /api/teams/{teamId}/uploads（Task 4.4 迁团队前缀）——
   * 字段名固定 file（服务端 uploads.rs 只认 name=file 字段），Bearer 走 httpFetch
   * 统一链（401 refresh 单飞复用）。FormData 不可手动设 Content-Type（boundary 由
   * 浏览器生成），doFetch 仅在 init.json 存在时补 JSON 头，此处天然不冲突。返回
   * wire::dto::UploadAck {id, kind(1图/2文档/3文件), mime, size, digest}，id 供
   * run 请求 attachments 引用。调用方（ChatPage）传会话归属团队 id。
   */
  async upload(teamId: string, file: File): Promise<UploadAck> {
    const form = new FormData();
    form.append('file', file, file.name);
    return this.httpFetch<UploadAck>(`/api/teams/${teamId}/uploads`, {
      method: 'POST',
      body: form,
    });
  }

  /**
   * 附件删除：DELETE /api/files/{id}——硬删（attachments 行 + 对象存储文件同删；
   * 权限与读路径 GET /api/files/{id} 同款边界：属主 ∨ 平台管理员，非属主 403、
   * 不存在/已删 404 经 httpFetch 归一 ApiError 抛出）。调用方（Composer）用于
   * 移除已上传未发送的草稿 chip 时同步清理服务端残留（选文件即上传的既有链路
   * 下，纯本地移除会留下不可回收的孤儿附件——QA 窄回归披露面）。
   */
  async deleteFile(id: string): Promise<void> {
    await this.httpFetch<void>(`/api/files/${id}`, { method: 'DELETE' });
  }

  /**
   * 附件库列表（item 316 G7 S1）：GET /api/attachments——本人属主 + 我可读会话
   * 协作臂（GLOBALVIEW 聚合，游标分页，无 total）。响应 Page<AttachmentDto>
   * （{items, nextCursor}）；过滤参数只收窄已可见行集（服务端过滤为准）。
   */
  listAttachments(query: ListAttachmentsQuery = {}): Promise<Page<AttachmentDto>> {
    return this.httpFetch(`/api/attachments${attachmentQueryString(query)}`);
  }

  /**
   * 会话附件清单（item 316 G7 S2）：GET /api/sessions/{id}/attachments——绑定行 ∪
   * 会话内标记行/锚候选 ∩ 可读（与 GET /api/files/{id} 同源判定）。404/403 经
   * httpFetch 归一 ApiError 抛出；响应 Page<AttachmentDto>。
   */
  listSessionAttachments(
    sessionId: string,
    query: ListSessionAttachmentsQuery = {},
  ): Promise<Page<AttachmentDto>> {
    return this.httpFetch(
      `/api/sessions/${encodeURIComponent(sessionId)}/attachments${attachmentQueryString(query)}`,
    );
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

  // ---- 组织与权限域（A1 Task 5.1/5.2 + Task 4.4 契约切换 Commit 1）----
  // 契约基线：分支 36c36b1（4.4 路由定稿 + C1 PermItemDto 补 parentId/可空 scope + C2
  // SessionCreateBody camelCase+alias）。对账依据：T1.FE1 清单 A1-A17/A22/A25。

  /**
   * GET /api/auth/me：原始 JSON（形状随后端演进——MeDto 或 phase3 旧形状），
   * 解析与降级归一在 meStore.parseMe，client 层不判形状。
   */
  getMe(): Promise<unknown> {
    return this.httpFetch('/api/auth/me');
  }

  // 平台域（PlatformAdmin 门控；4.4 定稿路径 /api/platform/*）。

  listTenants(): Promise<TenantDto[]> {
    return this.httpFetch('/api/platform/tenants');
  }

  /**
   * 建租户（4.4）：同一事务内建租户 + 默认团队 + 内置角色；adminUsername 已存在则
   * 直接加入，否则建号（adminPassword 必填）。省略 admin 时建"裸"租户（管理员后续
   * 经成员端点指派）——页面当前只暴露 name。
   */
  createTenant(body: {
    name: string;
    adminUsername?: string;
    adminPassword?: string;
    adminDisplayName?: string;
  }): Promise<{ id: string; name: string }> {
    return this.httpFetch('/api/platform/tenants', { json: body });
  }

  /** 租户改名/停用（PATCH /api/platform/tenants/{id}——PlatformAdmin；
   *  body name/enabled 可选字段，同名唯一校验服务端）。 */
  patchTenant(id: string, patch: { name?: string; enabled?: boolean }): Promise<unknown> {
    return this.httpFetch(`/api/platform/tenants/${id}`, { method: 'PATCH', json: patch });
  }

  /** 租户删除（硬删——2026-12-20 owner 裁定全平台删除一律硬删；级联清成员归属并
   *  失效判定缓存，内置 default 租户 4706 拒绝）。 */
  deleteTenant(id: string): Promise<void> {
    return this.httpFetch(`/api/platform/tenants/${id}`, { method: 'DELETE' });
  }

  /** 平台账号列表（可选搜索 q 与条数 limit）；行含 isPlatformAdmin/disabled/createdAt。 */
  listAccounts(query?: { q?: string; limit?: number }): Promise<AccountDto[]> {
    const params = new URLSearchParams();
    if (query?.q) params.set('q', query.q);
    if (query?.limit != null) params.set('limit', String(query.limit));
    const qs = params.toString();
    return this.httpFetch(`/api/platform/users${qs ? `?${qs}` : ''}`);
  }

  /** 建号（users 全局语义；口令至少 8 位）。 */
  createAccount(body: {
    username: string;
    password: string;
    displayName?: string;
  }): Promise<{ id: string }> {
    return this.httpFetch('/api/platform/users', { json: body });
  }

  /** 账号更新（停用/启用、重置密码、平台管理员切换）；最后平台管理员保护 4704。 */
  updateAccount(
    userId: string,
    patch: { displayName?: string; password?: string; platformAdmin?: boolean; disabled?: boolean },
  ): Promise<void> {
    return this.httpFetch(`/api/platform/users/${userId}`, { method: 'PATCH', json: patch });
  }

  /** 删除账号（软删 + 清全部成员关系；最后平台管理员保护 4704）。 */
  deleteAccount(userId: string): Promise<void> {
    return this.httpFetch(`/api/platform/users/${userId}`, { method: 'DELETE', json: {} });
  }

  // 租户域（/api/tenants/{tenantId}/...：4.4 已实现，路径同 5.1 预留）。

  /** 团队清单（缺省仅活跃；includeArchived=true 含归档行——W-NEW-08 契约提案，
   * Backend 落参前旧二进制忽略该参数=等价现语义，前向安全）。 */
  listTeams(tenantId: string, opts?: { includeArchived?: boolean }): Promise<TeamDto[]> {
    const q = opts?.includeArchived ? '?include_archived=true' : '';
    return this.httpFetch(`/api/tenants/${tenantId}/teams${q}`);
  }

  createTeam(tenantId: string, name: string): Promise<TeamDto> {
    return this.httpFetch(`/api/tenants/${tenantId}/teams`, { json: { name } });
  }

  updateTeam(
    tenantId: string,
    teamId: string,
    patch: { name?: string; archived?: boolean },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/teams/${teamId}`, {
      method: 'PATCH',
      json: patch,
    });
  }

  /** 租户成员派生视图（RBAC 精简）：各团队成员并集 + 行内来源团队标注——一人多团队
   * 多行；add/patch/remove 已退役，成员管理统一归团队页 /api/teams/{id}/members。 */
  listTenantMembers(tenantId: string): Promise<TenantMemberRow[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/members`);
  }

  // ---- 规则域（Shell 规则 / 审批规则——W-NEW 系三缺页笔2；门控 rules:manage）----

  listShellRules(tenantId: string): Promise<ShellRuleRow[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/shell-rules`);
  }

  /** 新建 Shell 规则（action：0 拒绝 / 1 询问 / 2 允许）。 */
  createShellRule(
    tenantId: string,
    body: { priority: number; pattern: string; action: number; enabled?: boolean; teamId?: string },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/shell-rules`, { json: body });
  }

  deleteShellRule(tenantId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/shell-rules/${id}`, {
      method: 'DELETE',
      json: {},
    });
  }

  listApprovalRules(tenantId: string): Promise<ApprovalRuleRow[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/approval-rules`);
  }

  /** 新建审批规则（scope：0 用户级 / 1 会话级）。 */
  createApprovalRule(
    tenantId: string,
    body: {
      scope: number;
      sessionId?: string;
      tool?: string;
      prefix?: string;
      enabled?: boolean;
      teamId?: string;
    },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/approval-rules`, { json: body });
  }

  deleteApprovalRule(tenantId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/approval-rules/${id}`, {
      method: 'DELETE',
      json: {},
    });
  }

  // ---- 计划任务域（三缺页笔3；门控 scheduler:manage；id 为自由 String）----

  listSchedules(tenantId: string): Promise<ScheduleRow[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/schedules`);
  }

  /** 新建/更新（upsert 语义：id 省略=服务端生成 uuid）。spec 三态
   * {kind:'cron',expr,timezone} | {kind:'at',at} | {kind:'every',period_secs}；
   * missedPolicy："skip" | "fire_once" | {catch_up:n}。 */
  upsertSchedule(
    tenantId: string,
    body: {
      id?: string;
      spec: ScheduleRow['spec'];
      targetSessionId: string;
      text: string;
      missedPolicy?: ScheduleRow['missedPolicy'];
      paused?: boolean;
    },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/schedules`, { json: body });
  }

  /** 暂停/恢复（PATCH set_paused；返回更新后行）。 */
  setSchedulePaused(tenantId: string, id: string, paused: boolean): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/schedules/${id}`, {
      method: 'PATCH',
      json: { paused },
    });
  }

  deleteSchedule(tenantId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/schedules/${id}`, {
      method: 'DELETE',
      json: {},
    });
  }

  /** 全平台用户目录搜索（W-NEW-11 邀请一步化 UI 闭环：租户管理员搜全局新账号
   * 拉入团队；q=username/displayName OR contains，disabled 停用号不出候选；
   * limit 缺省 20 封顶 50。门控 team:manage_members）。 */
  listDirectoryUsers(
    tenantId: string,
    opts?: { q?: string; limit?: number },
  ): Promise<DirectoryUserRow[]> {
    const qs = new URLSearchParams();
    if (opts?.q) qs.set('q', opts.q);
    qs.set('limit', String(opts?.limit ?? 20));
    return this.httpFetch(`/api/tenants/${tenantId}/directory-users?${qs.toString()}`);
  }

  /** 审计日志检索（audit feature；只读游标翻页——createdAt 兼作 before 游标；
   * camelCase query；limit 默认 50 上限 200。feature 未装配节点 404=调用方降级空态）。 */
  listAuditLogs(
    tenantId: string,
    opts?: { userId?: string; operation?: string; before?: string; limit?: number },
  ): Promise<AuditLogRow[]> {
    const qs = new URLSearchParams();
    if (opts?.userId) qs.set('userId', opts.userId);
    if (opts?.operation) qs.set('operation', opts.operation);
    if (opts?.before) qs.set('before', opts.before);
    qs.set('limit', String(opts?.limit ?? 50));
    return this.httpFetch(`/api/tenants/${tenantId}/audit-logs?${qs.toString()}`);
  }

  // 角色域（4.4 重组：/api/tenants/{tenantId}/roles；GET 需 member:manage 或
  // role:manage，写操作 role:manage）。body 为扁平 perms（后端 CreateRoleBody{name 必填,
  // perms}）——旧 menuPerms/resourcePerms 形状会被 serde 静默忽略，禁止回退。

  listRoles(tenantId: string): Promise<RoleDto[]> {
    return this.httpFetch(`/api/tenants/${tenantId}/roles`);
  }

  createRole(
    tenantId: string,
    body: { code: string; name: string; scope?: number; perms?: string[] },
  ): Promise<RoleDto> {
    return this.httpFetch(`/api/tenants/${tenantId}/roles`, { json: body });
  }

  /** 角色更新（名称/权限集，扁平 perms）。 */
  updateRole(
    tenantId: string,
    roleId: string,
    patch: { name?: string; perms?: string[] },
  ): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/roles/${roleId}`, {
      method: 'PATCH',
      json: patch,
    });
  }

  /** 删角色：内置 4702、被成员引用 4703。 */
  deleteRole(tenantId: string, roleId: string): Promise<void> {
    return this.httpFetch(`/api/tenants/${tenantId}/roles/${roleId}`, {
      method: 'DELETE',
      json: {},
    });
  }

  /** 权限码树（登录即可读）；PermItemDto 含 parentId/可空 scope（C1 对齐版）。 */
  getPermTree(): Promise<PermItemDto[]> {
    return this.httpFetch('/api/perm-tree');
  }

  // 团队域（/api/teams/{teamId}/members：4.4 已实现，同 5.1 预留）。

  listTeamMembers(teamId: string): Promise<MemberDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/members`);
  }

  /** 添加团队成员：只能添加本租户已有成员（4705），roleId 为本租户团队级角色。 */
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

  /** 团队可分配角色清单（4.5 新端点，team:manage_members）——TeamMembersPage 角色下拉直连。 */
  listTeamRoles(teamId: string): Promise<RoleDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/roles`);
  }

  // ---- skill 管理域（FE2；团队强绑定——所有查询携带当前 teamId，同名 slug 跨团队
  // 天然隔离：存储 (team_id, slug) 唯一，前端永不脱 teamId 即物理隔离）。门控
  // skill:read / 写 skill:manage。

  /** skill 摘要清单（无 content 全文——全文走 getSkillContent 专用回读）。 */
  listSkills(teamId: string): Promise<SkillDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/skills`);
  }

  // ── 插件域（W-NEW-13 批 1：五端点团队前缀，门控全 SKILL_MANAGE 复用——后端
  // 未建独立 plugin 码，前端菜单可见性与列表门控对齐 skill:manage）。PATCH body
  // 字段名=enabled（DTO 回显字段=status number，不对称实证）。更新端点后端 V1 无
  //（upload 仅 file 无 target_plugin_id）——操作列不设更新钮。

  /** 插件清单（本团队；裸数组）。 */
  listPlugins(teamId: string): Promise<PluginDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/plugins`);
  }

  /** 安装插件（multipart file=zip/tar.gz/tgz ≤50MB；FormData 不手动设 Content-Type——
   * boundary 由浏览器生成，同 upload 惯例）。回执含装入技能数与 MCP 数及名单摘要。 */
  uploadPlugin(
    teamId: string,
    file: File,
    opts?: { replace?: boolean },
  ): Promise<PluginInstallOutcome> {
    const form = new FormData();
    form.append('file', file, file.name);
    const replace = opts?.replace ?? false;
    form.append('replace', replace ? 'true' : 'false');
    return this.httpFetch(
      `/api/teams/${teamId}/plugins/upload?replace=${replace ? 'true' : 'false'}`,
      { method: 'POST', body: form },
    );
  }

  /** 插件详情（元数据；技能/MCP 名单后端 detail 未展开，V1 弹窗显元数据）。 */
  getPluginDetail(teamId: string, id: string): Promise<PluginDto> {
    return this.httpFetch(`/api/teams/${teamId}/plugins/${id}`);
  }

  /** 启停（body 字段名 enabled；回执 {status: 1|0}）。 */
  setPluginStatus(teamId: string, id: string, enabled: boolean): Promise<{ status: number }> {
    return this.httpFetch(`/api/teams/${teamId}/plugins/${id}`, {
      method: 'PATCH',
      json: { enabled },
    });
  }

  /** 卸载（目录+元数据行）。 */
  deletePlugin(teamId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/plugins/${id}`, { method: 'DELETE' });
  }

  /** GLOBALVIEW 二期：跨团队聚合 skill 清单（GET /api/skills——用户团队集 × 行级可见性
   * TEAM∨own∨团队manage∨grant；返回 {items}，DTO 行内 teamId 承载归属） */
  async listAllSkills(): Promise<SkillDto[]> {
    const page = await this.httpFetch<{ items: SkillDto[] }>('/api/skills');
    return page.items ?? [];
  }

  /** 上传技能压缩包安装（multipart file=.zip/.tar.gz/.tgz；不手动设 Content-Type）。
   * replace=true 时覆盖同团队内同 slug 的技能；冲突未开 replace 抛 409 ApiError（envelope.message）。 */
  uploadSkillArchive(
    teamId: string,
    file: File,
    opts?: { replace?: boolean; displayName?: string },
  ): Promise<SkillDto> {
    const form = new FormData();
    form.append('file', file, file.name);
    const replace = opts?.replace ?? false;
    form.append('replace', replace ? 'true' : 'false');
    if (opts?.displayName?.trim()) form.append('displayName', opts.displayName.trim());
    return this.httpFetch(
      `/api/teams/${teamId}/skills/upload?replace=${replace ? 'true' : 'false'}`,
      { method: 'POST', body: form },
    );
  }

  /** GLOBALVIEW 聚合插件清单（GET /api/plugins——成员团队集内有 skill:manage 的团队；行内带 teamId）。 */
  async listAllPlugins(): Promise<PluginDto[]> {
    const page = await this.httpFetch<{ items: PluginDto[] }>('/api/plugins');
    return page.items ?? [];
  }

  /** 新建 skill（slug 本团队内唯一；content = .md 全文，frontmatter + body）。 */
  createSkill(
    teamId: string,
    body: { slug: string; displayName: string; content: string; enabled?: boolean },
  ): Promise<{ id: string }> {
    return this.httpFetch(`/api/teams/${teamId}/skills`, { json: body });
  }

  /** 更新（content?/enabled?/version?；slug 不可改——V1 改名即删除重建）。 */
  updateSkill(
    teamId: string,
    id: string,
    patch: { content?: string; enabled?: boolean; version?: string; displayName?: string },
  ): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/skills/${id}`, { method: 'PATCH', json: patch });
  }

  /** 删除 skill（builtin 拒删）。 */
  deleteSkill(teamId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/skills/${id}`, { method: 'DELETE', json: {} });
  }

  /** skill .md 全文回读（列表投影不含 content）。 */
  getSkillContent(teamId: string, id: string): Promise<{ content: string }> {
    return this.httpFetch(`/api/teams/${teamId}/skills/${id}/content`);
  }

  // ---- MCP 管理域（FE2；同 skills 的团队强绑定与隔离口径）。门控 mcp:read / 写 mcp:manage。

  listMcpServers(teamId: string): Promise<McpServerDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/mcp-servers`);
  }

  /** GLOBALVIEW 二期：跨团队聚合 MCP server 清单（GET /api/mcp-servers——同 skills 口径） */
  async listAllMcpServers(): Promise<McpServerDto[]> {
    const page = await this.httpFetch<{ items: McpServerDto[] }>('/api/mcp-servers');
    return page.items ?? [];
  }

  /** 新建 MCP server（McpServerUpsert 形状；env/headers 明文上行，存储侧掩码）。 */
  createMcpServer(teamId: string, body: McpServerUpsert): Promise<{ id: string }> {
    return this.httpFetch(`/api/teams/${teamId}/mcp-servers`, { json: body });
  }

  /** 更新（command/args/env/baseUrl/headers/enabled?；slug 不可改）。 */
  updateMcpServer(
    teamId: string,
    id: string,
    patch: {
      displayName?: string;
      command?: string;
      args?: string[];
      env?: Record<string, string>;
      baseUrl?: string;
      headers?: Record<string, string>;
      enabled?: boolean;
    },
  ): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/mcp-servers/${id}`, {
      method: 'PATCH',
      json: patch,
    });
  }

  deleteMcpServer(teamId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/mcp-servers/${id}`, { method: 'DELETE', json: {} });
  }

  /** 连通性探测（ProbeResult）。 */
  probeMcpServer(teamId: string, id: string): Promise<ProbeResult> {
    return this.httpFetch(`/api/teams/${teamId}/mcp-servers/${id}/probe`, { json: {} });
  }

  // ---- 项目域（P2 批2 · FE3；团队强绑定隔离同全域口径）。门控 project:read /
  // 写 project:manage。删除 = 硬删（2026-12-20 owner 裁定：全平台删除一律硬删）；
  // 默认项目改名/删除双拒（边界格 A，1001 文案透出）；同团队 name 唯一。

  /** 项目清单。 */
  listProjects(teamId: string): Promise<ProjectDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/projects`);
  }

  getProject(teamId: string, id: string): Promise<ProjectDto> {
    return this.httpFetch(`/api/teams/${teamId}/projects/${id}`);
  }

  /** 新建项目（同团队 name 唯一，重名 1001）。 */
  createProject(teamId: string, body: { name: string; description?: string }): Promise<ProjectDto> {
    return this.httpFetch(`/api/teams/${teamId}/projects`, { json: body });
  }

  /** 更新（name?/description?——description 缺省不动、显式 null 清空；默认项目改名拒）。 */
  updateProject(
    teamId: string,
    id: string,
    patch: { name?: string; description?: string | null },
  ): Promise<ProjectDto> {
    return this.httpFetch(`/api/teams/${teamId}/projects/${id}`, { method: 'PATCH', json: patch });
  }

  /** 项目删除（QA-DEF-P2-10，硬删）：绑定会话事务内批量迁入团队默认项目——
   * 回执 data = { movedSessions }（迁移会话**计数**，归档回体的 project 字段随
   * 归档态退役）。 */
  deleteProject(teamId: string, id: string): Promise<{ movedSessions: number }> {
    return this.httpFetch(`/api/teams/${teamId}/projects/${id}`, { method: 'DELETE', json: {} });
  }

  // ---- 共享选人数据源（FE2）：团队全体成员（people 端点，任何成员可读）。

  listPeople(teamId: string): Promise<MemberDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/people`);
  }

  // ---- 模型供应商管理域（FE3；团队强绑定隔离同 skills/mcp）。门控 provider:read /
  // 写 provider:manage ∨ 属主/editor（§4.1 矩阵——写门在服务端按行判定，前端按钮显隐
  // 以 provider:manage 码为准）。protocol：1 openai-compatible / 2 anthropic。

  listProviders(teamId: string): Promise<ProviderDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/providers`);
  }

  /** GLOBALVIEW 二期：跨团队聚合供应商清单（GET /api/providers——同 skills 口径） */
  async listAllProviders(): Promise<ProviderDto[]> {
    const page = await this.httpFetch<{ items: ProviderDto[] }>('/api/providers');
    return page.items ?? [];
  }

  /** 新建供应商（apiKey 上行加密存储；列表只回 keySuffix）。 */
  createProvider(teamId: string, body: ProviderUpsert): Promise<ProviderDto> {
    return this.httpFetch(`/api/teams/${teamId}/providers`, { json: body });
  }

  /** 更新（PATCH 部分更新语义：字段空串/缺省 = 不变更；apiKey 换发才上行）。 */
  updateProvider(
    teamId: string,
    id: string,
    patch: {
      name?: string;
      protocol?: number;
      baseUrl?: string;
      apiKey?: string;
      enabled?: boolean;
    },
  ): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/providers/${id}`, { method: 'PATCH', json: patch });
  }

  deleteProvider(teamId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/providers/${id}`, { method: 'DELETE', json: {} });
  }

  /** GLOBALVIEW 一期：跨团队聚合会话列表（GET /api/sessions——用户团队集 ×
   * 行级可见性三臂；before/limit 游标契约同团队款；DTO=SessionDto，teamId 随行） */
  listAllSessions(before: string, limit: number): Promise<Page<SessionDto>> {
    const q = before
      ? `?before=${encodeURIComponent(before)}&limit=${limit}`
      : `?before=&limit=${limit}`;
    return this.httpFetch(`/api/sessions${q}`);
  }

  /** GLOBALVIEW 一期：跨团队聚合项目列表（GET /api/projects——用户所在团队集
   * 全项目；全量不分页） */
  listAllProjects(): Promise<Page<ProjectDto>> {
    return this.httpFetch(`/api/projects`);
  }

  /** 供应商绑定会话清单（QA-DEF-P2-09 删除影响面——契约提案：
   * GET /api/teams/:teamId/providers/:id/bound-sessions →
   * Array<{ id, title, lastActiveAt }>，按团队 + provider 可见性过滤（Backend 实现口径）。 */
  listProviderBoundSessions(
    teamId: string,
    id: string,
  ): Promise<Array<{ id: string; title: string; lastActiveAt: string }>> {
    return this.httpFetch(`/api/teams/${teamId}/providers/${id}/bound-sessions`);
  }

  /** 项目绑定会话清单（QA-DEF-P2-10 删除影响面——契约提案，同供应商款：
   * GET /api/teams/:teamId/projects/:id/bound-sessions →
   * Array<{ id, title, lastActiveAt }>，按团队 + 可见性过滤（Backend 实现口径）。 */
  listProjectBoundSessions(
    teamId: string,
    id: string,
  ): Promise<Array<{ id: string; title: string; lastActiveAt: string }>> {
    return this.httpFetch(`/api/teams/${teamId}/projects/${id}/bound-sessions`);
  }

  /** 连通性探针（ProbeResult：ok/message/models——可达模型清单）。 */
  probeProvider(teamId: string, id: string): Promise<ProbeResult> {
    return this.httpFetch(`/api/teams/${teamId}/providers/${id}/probe`, { json: {} });
  }

  // 模型管理（批4a tags 受控词表；/api/teams/{team_id}/models 路由族，provider:read/manage）。

  listModels(teamId: string): Promise<ModelDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/models`);
  }

  /** 新建模型（capabilities.tags 受控四值——词表外后端 1001）。 */
  createModel(teamId: string, body: ModelUpsert): Promise<{ id: string }> {
    return this.httpFetch(`/api/teams/${teamId}/models`, { json: body });
  }

  updateModel(teamId: string, id: string, patch: ModelUpsert): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/models/${id}`, { method: 'PATCH', json: patch });
  }

  deleteModel(teamId: string, id: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/models/${id}`, { method: 'DELETE', json: {} });
  }

  /** 可见性切换（1 团队可见 / 2 私有；spec §4.3）。 */
  setProviderVisibility(teamId: string, id: string, visibility: 1 | 2): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/resources/provider/${id}/visibility`, {
      method: 'PATCH',
      json: { visibility } satisfies VisibilityBody,
    });
  }

  /** 授权清单回读（GrantDto：userId/username/displayName/relation "viewer"|"editor"）。 */
  listProviderGrants(teamId: string, id: string): Promise<GrantDto[]> {
    return this.httpFetch(`/api/teams/${teamId}/resources/provider/${id}/grants`);
  }

  /** 授权全量覆写（PUT 语义：body 即完整授权清单——先清后写）。 */
  putProviderGrants(teamId: string, id: string, grants: GrantEntry[]): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/resources/provider/${id}/grants`, {
      method: 'PUT',
      json: { grants } satisfies ResourceGrantBody,
    });
  }

  /** 移除单条授权。 */
  removeProviderGrant(teamId: string, id: string, userId: string, relation: string): Promise<void> {
    return this.httpFetch(`/api/teams/${teamId}/resources/provider/${id}/grants/remove`, {
      method: 'POST',
      json: { userId, relation } satisfies GrantEntry,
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
