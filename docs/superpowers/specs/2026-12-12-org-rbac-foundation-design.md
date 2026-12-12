# 组织与权限基座设计方案（A1）

> 日期：2026-12-12
> 状态：定稿（五节设计逐节经用户确认；实现细节以本文为准）
> 定位：三级管理员（平台 / 租户 / 团队）+ 团队作为资源归属域 + 资源权限与菜单权限分离。
> 本文是「组织权限 → 项目域 → 模型供应商」三段中的第一段，后两段各自独立成文。
> 与总体设计（`2026-11-22-adk-agent-design.md`）冲突之处以本文为准，偏差登记见 §12。

---

## 0. 已拍板的决策

| # | 决策点 | 结论 |
|---|---|---|
| E1 | 拆分 | 三段子项目：**A1 组织与权限基座 → A2 项目域 → B 模型供应商**，各自一份 spec、一份计划、一轮实现 |
| E2 | 用户与团队 | 用户是**全局身份**（不隶属租户），可加入任意租户下的团队；角色按团队授予 |
| E3 | 资源权限粒度 | **类型级 + 实例级共享**：角色按「资源类型:动作」授权；单个资源可设私有或共享给指定成员 |
| E4 | 菜单权限 | 权限码分**菜单类**与**资源类**，两类都存 `role_permissions`，角色编辑器两个页签可独立勾选 |
| E5 | 账号来源 | 平台管理员管全部账号；租户管理员「添加成员」时账号不存在则顺手创建；团队管理员只能拉本租户已有成员 |
| E6 | 建模 | 新建 `teams` 表 + `tenant_members` / `team_members` 两张成员表；废弃 `org_units` / `org_unit_members` / `user_roles` |

---

## 1. 范围

**A1 交付**

1. 全局账号 + 平台管理员；租户管理。
2. 团队（租户下）、租户成员、团队成员、角色库（内置 + 自定义）。
3. 权限码分菜单类 / 资源类，按作用域判定，替换 `is_admin` 短路。
4. 实例级共享机制（可见性 + 授权），在供应商 / skill / MCP / 会话上由服务端强制。
5. 供应商 / skill / MCP / 会话挂团队；路由按团队限定；工具集按团队装配；清掉「默认租户」硬编码。
6. 前端：租户/团队切换器、菜单按权限显隐、6 个管理页面。
7. 引导与存量迁移；桌面单用户模式不退化。

**不在 A1**

- 项目域、会话归项目（A2）。
- 模型标签 / 参数 / 用途角色、供应商管理页面（B）。
- skill 与 MCP 的管理页面及其共享界面（三段均不含，保持 API-only）——A1 只交付共享的机制、API 与服务端强制。
- 会话共享界面（随 A2 会话重组时一并做）。
- 自助注册、邮件邀请、OIDC、API Token 登录、租户配额与计费、嵌套团队。
- 会话级工作目录（仍是全进程共享一个目录，留给 A2 的项目级工作目录解决）。

---

## 2. 数据模型

沿用全库规范（UUIDv7 主键、全外键、枚举 SMALLINT + CHECK、租户前导唯一键）。所有带 `tenant_id` 的业务表保留 `tenant_id`（分片键，§2.4 L3），`team_id` 是其下的归属域。不变量 `team.tenant_id == row.tenant_id` 由服务层保证。

### 2.1 身份与组织

```sql
users (                                   -- 改造：全局身份
  id             uuid PK,
  username       varchar(64) NULL,        -- 软删置 NULL（规范 12）
  deleted_username varchar(64) NULL,
  password_hash  varchar(256),
  display_name   varchar(128),
  is_platform_admin BOOLEAN NOT NULL DEFAULT false,   -- 原 is_admin
  created_at     timestamptz NOT NULL,
  disabled_at    timestamptz NULL,        -- 新增：停用 ≠ 删除
  deleted_at     timestamptz NULL,
  UNIQUE (username)                       -- uq_users_username（原 uq_users_tenant_username）
)

tenants (id PK, name, brand_ref, created_at)            -- 不变

teams (                                   -- 新增
  id          uuid PK,
  tenant_id   uuid NOT NULL FK→tenants,
  name        varchar(128) NOT NULL,
  created_by  uuid NOT NULL FK→users,
  created_at  timestamptz NOT NULL,
  archived_at timestamptz NULL,
  UNIQUE (tenant_id, name)
)

roles (                                   -- 改造：租户级角色库
  id          uuid PK,
  tenant_id   uuid NOT NULL,
  code        varchar(64) NOT NULL,
  name        varchar(128) NOT NULL,      -- 新增：显示名
  scope       smallint NOT NULL CHECK (scope IN (1, 2)),   -- 新增：1 租户级 2 团队级
  builtin     BOOLEAN NOT NULL DEFAULT false,              -- 新增
  created_at  timestamptz NOT NULL,                        -- 新增
  UNIQUE (tenant_id, code)
)

tenant_members (                          -- 新增
  tenant_id  uuid NOT NULL FK→tenants ON DELETE CASCADE,
  user_id    uuid NOT NULL FK→users ON DELETE CASCADE,
  role_id    uuid NOT NULL FK→roles,
  created_by uuid NOT NULL FK→users,
  created_at timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, user_id)
)

team_members (                            -- 新增
  team_id    uuid NOT NULL FK→teams ON DELETE CASCADE,
  user_id    uuid NOT NULL FK→users ON DELETE CASCADE,
  role_id    uuid NOT NULL FK→roles,
  created_by uuid NOT NULL FK→users,
  created_at timestamptz NOT NULL,
  PRIMARY KEY (team_id, user_id)
)

role_permissions (role_id FK CASCADE, perm_code)          -- 不变
perm_items (id PK, code UNIQUE, parent_id NULL, kind smallint NOT NULL DEFAULT 2)  -- 新增 kind：1 菜单 2 资源
grants (...)                              -- 复用，列不变；relation 取值 viewer / editor，subject_type 只用 1（user）
```

**删除**：`org_units`、`org_unit_members`、`user_roles` 三张表及其实体、路由、祖孙闭包代码。

**服务层强制的约束**
- 团队成员必须同时是所属租户的成员。
- 分配给成员的角色，其 `scope` 必须与所在层级一致（租户成员 ↔ 租户级角色，团队成员 ↔ 团队级角色）。
- 内置角色不可修改、不可删除。
- 一个租户不能移除或降级最后一个 `tenant_admin`。
- 平台不能降级、停用或删除最后一个平台管理员。

### 2.2 团队资源

`llm_providers`、`mcp_servers`、`skills`、`sessions` 四张表新增：

```sql
team_id        uuid NOT NULL FK→teams,
visibility     smallint NOT NULL DEFAULT 1 CHECK (visibility IN (1, 2)),   -- 1 团队 2 私有
owner_user_id  uuid NOT NULL FK→users     -- sessions 已有；其余三张新增
```

- `sessions.visibility` 默认值为 2（私有），其余三张默认 1（团队）。
- 唯一键收紧：`skills` 与 `mcp_servers` 的 `UNIQUE(tenant_id, slug)` → `UNIQUE(team_id, slug)`。
- 索引：`idx_skills_tenant` → `idx_skills_team (team_id)`；四张表各加 `(team_id)` 前导的列表索引；`sessions` 的属主列表索引改为 `(team_id, owner_user_id, last_active_at DESC)`。
- `llm_models` 不加列，团队随供应商。
- skill 物化路径从 `{root}/{tenant_id}/` 改为 `{root}/{team_id}/`。
- 供应商密钥的加密 AAD 保持 `llm_providers:{tenant_id}:{provider_id}`，存量密文不重加密；三处重复的 AAD 字面量收口到 `llm::api_key_aad`。

---

## 3. 权限模型

### 3.1 权限码

命名仍为 `域:动作`。Rust 侧唯一字面源是 `authz::perms::CATALOG`，每项声明 `code`、`kind`（菜单 / 资源）、`scope`（平台 / 租户 / 团队）。

| 作用域 | 资源码 | 菜单码 |
|---|---|---|
| 平台（仅 `is_platform_admin`，不可分配给角色） | `tenant:manage`、`user:manage` | `menu:platform`、`menu:tenants`、`menu:accounts` |
| 租户 | `team:manage`、`member:manage`、`role:manage`、`audit:read`、`rules:manage`、`scheduler:manage` | `menu:tenant`、`menu:teams`、`menu:tenant_members`、`menu:roles` |
| 团队 | `team:manage_members`、`provider:read`、`provider:use`、`provider:manage`、`skill:read`、`skill:use`、`skill:manage`、`mcp:read`、`mcp:use`、`mcp:manage`、`session:create`、`session:manage_any` | `menu:sessions`、`menu:team`、`menu:team_members` |

- 原 `org:manage` 拆为 `team:manage` + `member:manage` + `role:manage`；`tenant:manage` 从租户作用域移到平台作用域。
- 团队级码也可以分配给租户级角色，此时对该租户下**所有团队**生效。
- 权限码经迁移幂等播种（与 skill 迁移同款三方言写法）。

### 3.2 内置角色

每个租户创建时播种四份，权限集是代码常量（`authz::perms::BUILTIN_ROLES`）。

| code | 显示名 | scope | 权限集 |
|---|---|---|---|
| `tenant_admin` | 租户管理员 | 租户 | 全部租户级码 + 全部团队级码（资源与菜单） |
| `tenant_member` | 租户成员 | 租户 | 无（进团队的前提） |
| `team_admin` | 团队管理员 | 团队 | 全部团队级码（资源与菜单） |
| `team_member` | 团队成员 | 团队 | `session:create`、各类 `*:read` / `*:use`、`menu:sessions` |

自定义角色由持 `role:manage` 的人创建，选 scope，菜单码与资源码分别勾选。分配时受 §2.1 的 scope 一致性约束。

### 3.3 判定链

`GrantsBook::has_perm(user, scope, code)`：

1. **平台码**：`is_platform_admin` 为真即通过，否则恒拒。
2. **租户作用域**：用户在该租户的成员行所挂角色的权限集。
3. **团队作用域**：团队角色权限集 ∪ 所在租户的租户级角色权限集。
4. **默认拒绝**。

平台管理员对租户/团队资源**没有**隐式旁路：要用某团队的资源，必须是该团队成员。引导脚本会把首个管理员同时设为默认租户的 `tenant_admin` 与默认团队的 `team_admin`。

**缓存**：有效权限集按「用户 + 作用域」缓存 30 秒（kv cache）。成员、角色分配、授权变更时对受影响用户立即失效（epoch 机制沿用现状）；角色权限集变更时对该角色的全部成员逐个失效。

---

## 4. 实例级共享

- **可见性**：`团队`（供应商 / MCP / skill 的默认值）或 `私有`（会话的默认值）。
- **授权**：`grants` 行，`subject_type = 1`（user）、`relation ∈ {viewer, editor}`；被授权人必须是本团队成员。
- **属主**：资源的 `owner_user_id`。

### 4.1 访问矩阵（X ∈ provider / skill / mcp_server，在团队 T 内）

| 动作 | 放行条件 |
|---|---|
| 新建 | `X:manage` |
| 查看 | `X:read` 且（团队可见 ∨ 属主 ∨ 有授权 ∨ `X:manage`） |
| 使用 | 可查看 且 `X:use` |
| 修改 | `X:manage` ∨ 属主 ∨ `editor` 授权 |
| 删除 / 共享 / 改可见性 | `X:manage` ∨ 属主 |

### 4.2 会话

| 动作 | 放行条件 |
|---|---|
| 新建 | 在 T 内持 `session:create` |
| 查看（单查、回放、子代理列表、审批列表） | 属主 ∨ `session:manage_any` ∨ 授权 |
| 写（改设置、运行、steer、取消、审批决定） | 属主 ∨ `session:manage_any` ∨ `editor` 授权 |
| 删除 / 共享 / 改可见性 | 属主 ∨ `session:manage_any` |

会话列表 = 自己的 ∪ 持 `session:manage_any` 时的全团队 ∪ 被授权的。

### 4.3 共享 API

```
PUT  /api/teams/{team_id}/resources/{type}/{id}/visibility   { visibility: 1 | 2 }
GET  /api/teams/{team_id}/resources/{type}/{id}/grants       → { grants: [{ userId, username, displayName, relation }] }
PUT  /api/teams/{team_id}/resources/{type}/{id}/grants       { grants: [{ userId, relation }] }   -- 整体替换
GET  /api/teams/{team_id}/people                             → 团队全体成员（共享选人用，任何成员可读）
```

`type ∈ provider | skill | mcp_server | session`。存量 `grants.relation = 'reader'` 迁为 `viewer`。

### 4.4 上传

上传不挂在会话上（附件行的 `session_id` 为空，发送消息时才被引用），所以不进会话矩阵：`POST /api/teams/{team_id}/uploads`，任何团队成员可上传；`GET /api/files/{id}` 由附件行反查团队，属主或该团队的 `session:manage_any` 可读。

---

## 5. API 面

`AuthPrincipal` 从 `{ user_id, tenant_id, is_admin }` 变为 `{ user_id, is_platform_admin }`。请求的租户 / 团队上下文一律从路径取。

| 层级 | 路径 | 门控 |
|---|---|---|
| 平台 | `GET/POST /api/platform/tenants`；`GET/POST /api/platform/users`；`PATCH/DELETE /api/platform/users/{id}` | `PlatformAdmin` |
| 租户 | `/api/tenants/{tenant_id}/teams[...]`、`.../members[...]`、`.../roles[...]`、`.../shell-rules[...]`、`.../approval-rules[...]`、`.../schedules[...]`、`.../audit-logs` | `TenantCtx` + 租户作用域权限码 |
| 团队 | `/api/teams/{team_id}/members[...]`、`.../roles`、`.../providers[...]`、`.../models[...]`、`.../skills[...]`、`.../mcp-servers[...]`、`.../sessions`、`.../uploads`、`.../people`、`.../resources/...` | `TeamCtx` + 团队作用域权限码 + §4 矩阵 |
| 会话 | `/api/sessions/{id}/...` | 路径不变；由会话的 `team_id` 反查团队后判定 |
| 只读 | `GET /api/perm-tree` | 登录即可（返回 code / kind / scope） |

原 `/api/providers`、`/api/models`、`/api/mcp-servers`、`/api/skills`、`/api/sessions`（列表与新建）、`/api/uploads`、`/api/users`、`/api/roles`、`/api/tenants`、`/api/org-units`、`/api/grants`、`/api/shell-rules`、`/api/approval-rules`、`/api/schedules`、`/api/audit-logs` 全部移除，不做双路径。

### 5.1 提取器

| 提取器 | 产出 | 失败语义 |
|---|---|---|
| `PlatformAdmin` | `AuthPrincipal`（断言 `is_platform_admin`） | 403 |
| `TenantCtx` | `tenant_id`、`AuthPrincipal`、该用户在此租户的有效权限集 | 租户不存在或用户不是该租户成员 → 404 |
| `TeamCtx` | `team_id`、`tenant_id`、`AuthPrincipal`、该用户在此团队的有效权限集 | 团队不存在、已归档或用户不在其中 → 404 |

两者都从路径参数 `tenant_id` / `team_id` 读取。持码与否由处理器经 `ctx.require(code)` 判定，不足则 403。会话路由统一经 `SessionCtx`（读会话行 → 团队 → 权限集 → 属主 / 授权关系）。

### 5.2 新端点明细

**平台**
- `POST /api/platform/tenants { name, adminUsername, adminPassword?, adminDisplayName? }`：同一事务内建租户、默认团队、内置角色、首个租户管理员。`adminUsername` 已存在则直接加入，否则创建账号（此时 `adminPassword` 必填）。
- `PATCH /api/platform/users/{id} { displayName?, password?, platformAdmin?, disabled? }`。
- `DELETE` 为软删（用户名迁 `deleted_username`），并清除其全部成员关系。

**租户**
- `GET/POST /api/tenants/{tenant_id}/teams`、`PATCH /api/tenants/{tenant_id}/teams/{team_id} { name?, archived? }`：`team:manage`。
- `GET/POST /api/tenants/{tenant_id}/members`、`PATCH/DELETE .../members/{user_id}`：`member:manage`。添加时 `roleCode` 必填；用户名不存在则建号（`password` 必填），已存在则直接加入。移除租户成员同时移除其在本租户全部团队的成员关系。
- `GET /api/tenants/{tenant_id}/roles`：`member:manage` 或 `role:manage`。`POST`、`PATCH/DELETE .../roles/{role_id}`：`role:manage`。角色仍被成员引用时拒绝删除。

**团队**
- `GET/POST /api/teams/{team_id}/members`、`PATCH/DELETE .../members/{user_id}`：`team:manage_members`。只能添加本租户已有成员。
- `GET /api/teams/{team_id}/roles`：`team:manage_members`，返回本租户可分配的团队级角色。
- 资源端点的门控按 §4.1：列表与单查 `*:read`，新建 / 修改 / 删除 `*:manage`（属主与 `editor` 例外按矩阵），`GET /api/teams/{team_id}/models` 只需 `provider:read`。

### 5.3 认证端点

- `POST /api/auth/login { username, password }`：只凭全局用户名。停用账号与密码错误同一文案（2003，防探测）。
- `GET /api/auth/me` 一次返回：

```json
{
  "user": { "id", "username", "displayName" },
  "isPlatformAdmin": true,
  "tenants": [ { "id", "name", "roleCode", "roleName", "perms": [] } ],
  "teams":   [ { "id", "tenantId", "tenantName", "name", "roleCode", "roleName", "perms": [] } ]
}
```

`teams[].perms` 是合并后的团队作用域权限集。前端的菜单、路由、按钮显隐只依赖这一个响应。

### 5.4 错误码

组织域业务错误走 4700–4799 子段（认证授权细节），HTTP 状态沿用 `error_map` 的 400：

| 码 | 语义 |
|---|---|
| 4701 | 最后一个租户管理员不可移除或降级 |
| 4702 | 内置角色不可修改或删除 |
| 4703 | 角色仍被成员引用，不可删除 |
| 4704 | 最后一个平台管理员不可降级、停用或删除 |
| 4705 | 成员必须先属于该租户 |

越权仍是 3001（403）；不存在或不在其中的租户 / 团队 / 资源是 3002（404，防探测合并）。

### 5.5 协议

`wire::PROTOCOL_VERSION` 加一；新增 DTO 经 ts-rs 导出并登记到 `export.rs` 清单与前端 `types/index.ts`。

---

## 6. 运行时（清掉默认租户）

现状是启动时取「第一行租户」当默认租户，装配进工具集、审批门、审计桥、web_fetch、后台 runner。A1 之后租户与团队一律由**会话所属团队**推导。

1. **工具集按团队装配**。「内置 + 浏览器」仍是全局成员；「MCP + skill」按团队惰性装配并缓存，会话运行时按 `sessions.team_id` 取。资源变更后经 bus 失效广播重建——MCP 的广播已在发但只有测试订阅，这次把订阅端接上。
2. **审批门**。`ApprovalGateImpl` 不再在构造时固化租户；需要租户的方法改为显式参数，会话视图 `for_session(tenant_id, session_id, user_id)`。工具执行时的裁决从调用上下文取租户（平台身份约定 `app_name = tenant_id`），HTTP 端从会话行取。
3. **web_fetch 摘要模型**：按发起调用的会话所属租户解析。
4. **goal / scheduler / 子代理的后台 runner**：模型与工具集按该 run 的 `app_name`（租户）与会话的 `team_id` 解析，不再用启动时抓到的默认租户与默认模型。
5. **审计**。HTTP 审计中间件的租户从请求作用域取：提取器与 `SessionCtx` 把解析出的租户写入请求扩展，中间件在处理器返回后读取；平台级操作记 `Uuid::nil()`。治理审计桥的兜底租户改为 `Uuid::nil()`，命中兜底时打 Warn。

`sessions.tenant_id` 保留并继续作为写入 `session_events`、`attachments`、`approval_pending`、`audit_logs` 等表的租户来源。

---

## 7. 前端

沿用现有做法：React 19 + HashRouter、手写 API client、无 UI 组件库、静态中文文案，不引入新依赖。

- **上下文**：登录后拉一次 `/api/auth/me` 存入 `meStore`；「当前租户 / 当前团队」存 localStorage，切换器在侧栏头部下方。只有一个时也照常显示。没有任何团队时显示空态并隐藏「新建会话」。
- **菜单注册表** `src/menus.ts`：静态，每个节点声明 `key`、`perm`、`scope`、`path`、`label`、`children`。可见性：平台节点看 `isPlatformAdmin`；租户节点看当前租户的权限码；团队节点看当前团队合并后的权限码。侧栏导航由注册表渲染，路由用 `<RequirePerm>` 守卫，页内按钮用同一个 `usePerm(code)`。
- 打开不属于当前团队的会话时，自动把当前团队切到该会话的团队。

| 页面 | 路由 | 能做什么 |
|---|---|---|
| 租户管理 | `/platform/tenants` | 列表；创建租户并指定首个租户管理员 |
| 账号管理 | `/platform/accounts` | 列表、创建、停用/启用、重置密码、设为/取消平台管理员 |
| 团队管理 | `/tenants/:tenantId/teams` | 列表、创建、改名、归档 |
| 租户成员 | `/tenants/:tenantId/members` | 列表、添加成员（不存在则建号）、移除、改角色 |
| 角色管理 | `/tenants/:tenantId/roles` | 自定义角色增删改；菜单权限与资源权限两个页签；内置角色只读 |
| 团队成员 | `/teams/:teamId/members` | 列表、添加本租户已有成员、移除、改角色 |

**会话侧的连带改动**：侧栏会话列表与新建会话改走 `/api/teams/{team_id}/sessions`；聊天页与会话设置页的 `GET /api/models` 改走团队路径（门控降为 `provider:read`）。会话设置页「模型下拉选了不生效」属于模型域，留给 B。

---

## 8. 迁移与引导

### 8.1 存量迁移（`m20261212_000001_org_rbac`，按后端分支，单向）

1. 建 `teams` / `tenant_members` / `team_members`。
2. `roles` 加 `name` / `scope` / `builtin` / `created_at`；`perm_items` 加 `kind`。
3. `users`：`DROP INDEX uq_users_tenant_username` → `CREATE UNIQUE INDEX uq_users_username` → `DROP COLUMN tenant_id` → `is_admin` 改名 `is_platform_admin` → 加 `disabled_at`。
4. 四张资源表加 `team_id` / `visibility`（三张加 `owner_user_id`），收紧唯一键与索引。
5. 数据回填（纯 SQL，三方言各一份）：
   - 每个租户建一个「默认团队」，既有行的 `team_id` 指向它。
   - 供应商 / MCP / skill 的属主取该租户原来的管理员，没有则取任一用户。
   - 删除旧 `superadmin` 角色，播种四个内置角色及其权限；其余既有角色 `name = code`、`scope = 1`。
   - 每个用户进原租户：原 `is_admin` → `tenant_admin` + 默认团队的 `team_admin`，其他人 → `tenant_member` + `team_member`。
   - `grants.relation` 的 `reader` → `viewer`；`perm_items.kind` 按 `menu:` 前缀回填。
6. 删表 `user_roles` / `org_units` / `org_unit_members`。

`down` 为空操作：回滚只回代码不回数据（仓库既有先例）。

**SQLite 的两个坑与对策**
- `users` 被 8 处外键引用，不能重建表——`DROP TABLE` 会触发子表级联删除。所以用 `DROP COLUMN`，不重建。
- 给四张已有表加 `NOT NULL team_id` + 外键必须重建表，而 sqlx 的 SQLite 连接默认 `foreign_keys = ON`，重建被引用的 `sessions`、`llm_providers` 同样会级联。对策是在**同一段多语句脚本**里：`PRAGMA foreign_keys=OFF` → 建新表 → 搬数据 → 删旧表 → 改名 → 重建索引 → `PRAGMA foreign_key_check` → `PRAGMA foreign_keys=ON`。sea-orm-migration 2.0.4 在 SQLite 上默认不开事务跑迁移，同一段脚本走同一连接。

### 8.2 引导

- `admin-cli bootstrap`：默认租户 → 默认团队 → 内置角色 → 平台管理员，并把它设为该租户的 `tenant_admin` 与默认团队的 `team_admin`。幂等。
- 桌面配对：首次配对做同样的事（租户 `local`、用户 `local-user`），之后行为不变。首启初始化逻辑抽成 `authz::bootstrap` 供 admin-cli 与配对共用。
- `admin-cli` 的 `user` 子命令改为全局账号语义；`mcp import` 增加 `--team`。

---

## 9. 测试

| 层 | 覆盖 |
|---|---|
| 迁移 | 用旧 schema 造带子表数据的 SQLite 库，跑完迁移断言子表行数不变、`team_id` 全部回填、成员关系正确、`foreign_key_check` 无违例 |
| authz | 判定链每一条；缓存失效（成员变更即时、角色变更波及成员）；§4 矩阵逐格；内置角色播种幂等 |
| 组织服务 | 建租户的原子性；scope 一致性；最后一个租户管理员 / 平台管理员的保护；建号即加入 |
| 路由 | 每个新端点的 401 / 403 / 200；越权用例（非成员访问团队、拉非本租户成员进团队、跨租户读、非属主改私有资源） |
| 装配 | 两个团队各有 skill / MCP，会话只拿到本团队的工具集；失效广播后重建 |
| 审批门 | 两个租户各自的 shell 规则只作用于本租户会话 |
| 前端 | 菜单注册表 × 权限码的可见性；切换器的状态迁移 |

外加全量 `cargo test`、`cargo clippy`、`pnpm test`、`pnpm build`。

---

## 10. 风险与对策

| 风险 | 对策 |
|---|---|
| SQLite 重建表时级联删除子表 | FK 关闭与重开在同一段脚本内；迁移测试必须带子表数据 |
| `DROP COLUMN` 依赖 SQLite ≥ 3.35 | sqlx 自带的 SQLite 远高于此；迁移测试覆盖 |
| 改动面横跨认证、路由、运行时，测试调用点多 | 分四段提交：附加式 schema 与引擎 → 审批门 → 按团队装配 → 身份与路由切换；每段全绿后再进下一段 |
| 角色权限集变更的失效成本 | 按角色查成员逐个失效，成员规模可控；超出预期时再改为角色 epoch |
| 存量 `reader` 授权 | 迁移统一改写；服务层只认 `viewer` / `editor` |

---

## 11. 对后续两段的接口

- **A2 项目域**：`projects` 表挂在团队下，`sessions` 增加 `project_id`；项目沿用本文的 `visibility` + `grants` 机制与 §4 的矩阵形态；项目级工作目录替换全进程共享目录。
- **B 模型供应商**：供应商页面的门控直接复用 `provider:read` / `provider:use` / `provider:manage` 与实例级可见性；会话内选择器只列出「可查看且可使用」的供应商。

---

## 12. 与总体设计的偏差登记

| 总体设计原文 | 本文结论 |
|---|---|
| §1.2 authz：「组织树 / 角色 / 授权簿 / 祖孙闭包继承 / 六步判定」 | 改为「租户 / 团队两级成员关系 + 角色权限集 + 授权簿」；组织树与闭包继承不做 |
| §2.2 `users` 带 `tenant_id`、`is_admin` | 用户全局化；`is_admin` → `is_platform_admin` |
| §2.2 `org_units` / `org_unit_members` / `user_roles` | 删除 |
| §4.1 权限码清单（七码 + 后续追加） | 以 §3.1 为准；新增 `*:read` / `*:use` 与 `menu:*` |
| §4.1 管理面端点 `/api/org-units`、`/api/users`、`/api/tenants`、`/api/roles`、`/api/grants` | 以 §5 为准，全部按平台 / 租户 / 团队路径重排 |
| §4.1 「管理面页面为二期」 | A1 交付平台与租户的管理页面 |
| §5.3 首次部署引导（首租户 + 首管理员） | 同时建默认团队与成员关系 |
| 「project（共享工作区）」为二期占位 | 拆为独立的 A2 |
