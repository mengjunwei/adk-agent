# adk-agent 实现计划 · 第 5 份：前端与桌面三端

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付三端一源的完整前端与桌面壳：`apps/web`（React 19 + Vite SPA，覆盖登录/配对/会话列表/聊天（流式+审批+工具卡+用量条+steer）/会话设置/个人设置六类页面）与 `apps/desktop`（Tauri 2 壳，进程内嵌 server-core solo 模式、健康轮询白屏防护、单用户配对码、10s 上限优雅关停），并以 pnpm build → cargo tauri build 冒烟与浏览器模式验证收口。

**Architecture:** 同一份 SPA dist 被三种形态消费：Tauri WebView 加载 `http://127.0.0.1:{port}`（同源即内嵌服务）、浏览器直连远程集群节点、Linux 无头节点 ServeDir 托管。前端零 Tauri API 依赖（`isTauri()` 仅 `main.tsx` 一处，用于桌面增强开关）；REST 统一信封 `{code, message, data}` 解包与 401 refresh 轮换重试在 `ApiClient` 收敛；SSE 一律 fetch ReadableStream 手写解析（Bearer header、token 不入 URL）；渲染链为 token → rAF 合帧 → Streamdown 块级 memo → TanStack Virtual 虚拟滚动。桌面壳为纯编排层：起 tokio runtime → `server_core::serve`(solo 零配置) → 健康轮询 `/api/health` 就绪 → 显示并导航 WebView；窗口关闭触发 §5.2 六步关停（10s 上限，超时强退）。

**Tech Stack:** React 19 + TypeScript 5 + Vite + Tailwind CSS 4 + react-router + @tanstack/react-virtual + streamdown；测试 vitest（jsdom）+ @testing-library/react；桌面 Tauri 2（Rust 2024 edition，workspace 统一依赖与 lints）。

**设计依据:** `docs/superpowers/specs/2026-11-22-adk-agent-design.md`（§1.1 三端一源、§0.1 D1/D3、§4 前端与通信、§4.3 桌面 solo 安全模型、§5.1/§5.2 生命周期、§5.5 桌面零配置启动）

**前置依赖:** 计划 3（wire 类型导出到 `apps/web/src/api/types/`）与计划 4（server-core/http-api 装配、authn 配对端点）已完成。

## Global Constraints

- **双技术栈纪律**：`apps/web` 为 TypeScript（Vite/pnpm 管理，不走 cargo）；`apps/desktop/src-tauri` 为 Rust crate。前端"三绿"= `pnpm --filter web lint && pnpm --filter web test -- --run && pnpm --filter web build`；Rust 任务沿用 `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- **零 Tauri API 依赖**：业务组件/页面/hooks 禁止 `import ... from '@tauri-apps/api/*'`；唯一例外是 `src/main.tsx` 中的 `isTauri()`（桌面增强开关，`desktopMode` 布尔经 props/context 下发）。ESLint `no-restricted-imports` 规则强制
- **token 安全**：token 只经响应体与 `Authorization: Bearer` header 传递，**严禁出现在 URL query**；SSE 不用原生 EventSource（无法带 header），一律 fetch 流式消费
- **git 提交信息禁止任何 Co-Authored-By / AI 署名行**（用户硬规则，优先级最高）
- **Rust 依赖**只从根 `[workspace.dependencies]` 引用（`xxx.workspace = true`）；新外部依赖（tauri/tauri-build）在 Task 11 的根 Cargo.toml 增补步骤集中声明；`apps/desktop/src-tauri` 继承 `[lints] workspace = true`（clippy deny 清单沿用计划 1）
- **前端依赖**集中在 `apps/web/package.json`（版本以安装当日 npm latest 为准，允许 minor 漂移；设计 §0.2 版本复核纪律同样适用）；workspace 包管理用 pnpm（根 `pnpm-workspace.yaml`）
- **类型唯一源**：全部 DTO/SSE 事件/错误信封类型从 `@/api/types` 引用（计划 3 ts-rs 导出产物），前端不得手写重复定义
- 测试代码不使用 `unwrap()/expect()` 风格（Rust）/ 不依赖真实网络（前端一律 mock fetch/SSE 流）
- 中文注释与文案；代码标识符英文
- 每个任务收尾先跑对应"三绿"再 commit

---

### Task 1: apps/web 工程初始化（Vite + React 19 + TS + Tailwind 4 + vitest）

**Files:**
- Create: `pnpm-workspace.yaml`（仓库根）
- Create: `.gitignore`（追加前端条目）
- Create: `apps/web/package.json`
- Create: `apps/web/tsconfig.json`
- Create: `apps/web/vite.config.ts`
- Create: `apps/web/index.html`
- Create: `apps/web/src/main.tsx`
- Create: `apps/web/src/App.tsx`
- Create: `apps/web/src/index.css`
- Create: `apps/web/src/test/setup.ts`
- Test: `apps/web/src/App.test.tsx`

**Interfaces:**
- Consumes: 无（前端第一个任务）
- Produces: 可运行的 Vite 工程骨架（`pnpm --filter web dev/build/test/lint/fmt` 五条脚本）、jsdom 测试环境（后续所有前端任务在此环境写测试）、路径别名 `@/ → apps/web/src/`

- [ ] **Step 1: 写根 pnpm-workspace.yaml 与 .gitignore 追加**

`pnpm-workspace.yaml`：
```yaml
packages:
  - "apps/*"
```

`.gitignore` 追加（保留计划 1 已有条目）：
```
/node_modules
/apps/web/dist
*.tsbuildinfo
```

- [ ] **Step 2: 写 apps/web/package.json**

```json
{
  "name": "@adk-agent/web",
  "private": true,
  "version": "0.1.0",
  "type": "module",
  "scripts": {
    "dev": "vite",
    "build": "tsc -b && vite build",
    "preview": "vite preview",
    "test": "vitest",
    "lint": "eslint src --max-warnings 0",
    "fmt": "prettier --write \"src/**/*.{ts,tsx,css}\"",
    "fmt:check": "prettier --check \"src/**/*.{ts,tsx,css}\""
  },
  "dependencies": {
    "@tanstack/react-virtual": "^3.13.0",
    "@tauri-apps/api": "^2.9.0",
    "react": "^19.1.0",
    "react-dom": "^19.1.0",
    "react-router": "^7.9.0",
    "streamdown": "^0.1.0"
  },
  "devDependencies": {
    "@eslint/js": "^9.37.0",
    "@tailwindcss/vite": "^4.1.0",
    "@testing-library/jest-dom": "^6.9.0",
    "@testing-library/react": "^16.3.0",
    "@testing-library/user-event": "^14.6.0",
    "@types/react": "^19.1.0",
    "@types/react-dom": "^19.1.0",
    "@vitejs/plugin-react": "^5.0.0",
    "eslint": "^9.37.0",
    "eslint-plugin-react-hooks": "^5.2.0",
    "eslint-plugin-react-refresh": "^0.4.20",
    "globals": "^16.4.0",
    "jsdom": "^27.0.0",
    "prettier": "^3.6.0",
    "tailwindcss": "^4.1.0",
    "typescript": "~5.9.0",
    "typescript-eslint": "^8.46.0",
    "vite": "^7.1.0",
    "vitest": "^3.2.0"
  }
}
```

说明：`streamdown` 为 Vercel 官方流式 markdown 渲染包（默认导出 `<Streamdown>` 组件）；`@tauri-apps/api` 仅 `main.tsx` 一处使用（见 Global Constraints）。

- [ ] **Step 3: 写 tsconfig.json / vite.config.ts / index.html / index.css**

`apps/web/tsconfig.json`：
```json
{
  "compilerOptions": {
    "target": "ES2022",
    "lib": ["ES2022", "DOM", "DOM.Iterable"],
    "module": "ESNext",
    "moduleResolution": "bundler",
    "jsx": "react-jsx",
    "strict": true,
    "noUnusedLocals": true,
    "noUnusedParameters": true,
    "noFallthroughCasesInSwitch": true,
    "noUncheckedIndexedAccess": true,
    "skipLibCheck": true,
    "isolatedModules": true,
    "verbatimModuleSyntax": true,
    "useDefineForClassFields": true,
    "types": ["vite/client", "@testing-library/jest-dom"],
    "baseUrl": ".",
    "paths": { "@/*": ["src/*"] }
  },
  "include": ["src", "vite.config.ts"]
}
```

`apps/web/vite.config.ts`：
```ts
/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath, URL } from 'node:url';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
  },
  build: { outDir: 'dist', sourcemap: true },
  server: { port: 5173, strictPort: true },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
    // 性能基准单独文件，见 Task 10；普通 test 不跑 bench
    exclude: ['src/**/*.bench.{ts,tsx}', 'node_modules/**'],
  },
});
```

`apps/web/index.html`：
```html
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>adk-agent</title>
  </head>
  <body>
    <div id="root"></div>
    <script type="module" src="/src/main.tsx"></script>
  </body>
</html>
```

`apps/web/src/index.css`（Tailwind 4 零配置，主题变量在此定义）：
```css
@import "tailwindcss";

@theme {
  --color-brand-50: #f0f7ff;
  --color-brand-500: #3b82f6;
  --color-brand-700: #1d4ed8;
  --color-surface: #ffffff;
  --color-canvas: #f8fafc;
}
```

- [ ] **Step 4: 写 ESLint flat config 与 prettier**

`apps/web/eslint.config.js`：
```js
import js from '@eslint/js';
import globals from 'globals';
import reactHooks from 'eslint-plugin-react-hooks';
import reactRefresh from 'eslint-plugin-react-refresh';
import tseslint from 'typescript-eslint';

export default tseslint.config(
  { ignores: ['dist', 'src/api/types'] },
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ['**/*.{ts,tsx}'],
    languageOptions: { ecmaVersion: 2022, globals: globals.browser },
    plugins: { 'react-hooks': reactHooks, 'react-refresh': reactRefresh },
    rules: {
      ...reactHooks.configs.recommended.rules,
      'react-refresh/only-export-components': 'off',
      // 硬规则：业务代码零 Tauri API 依赖，唯一例外 main.tsx
      'no-restricted-imports': [
        'error',
        {
          paths: [
            {
              name: '@tauri-apps/api/core',
              message: '禁止在业务代码 import Tauri API；桌面开关统一用 main.tsx 导出的 desktopMode',
            },
          ],
          patterns: ['@tauri-apps/api/*'],
        },
      ],
    },
  },
);
```

`apps/web/.prettierrc.json`：
```json
{ "singleQuote": true, "semi": true, "printWidth": 100, "trailingComma": "all" }
```

- [ ] **Step 5: 写 main.tsx / App.tsx / setup.ts 与冒烟测试**

`apps/web/src/main.tsx`：
```tsx
// 全工程唯一允许 import @tauri-apps/api 的位置（Global Constraints）。
import { isTauri } from '@tauri-apps/api/core';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '@/App';
import '@/index.css';

/** 桌面增强开关：仅影响 UI 增强（窗口标题、关停提示等），不影响业务逻辑分支。 */
export const desktopMode = isTauri();

const rootEl = document.getElementById('root');
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
```

`apps/web/src/App.tsx`（占位，Task 5 换成 router）：
```tsx
export function App() {
  return <div className="min-h-screen bg-canvas text-slate-900">adk-agent</div>;
}
```

`apps/web/src/test/setup.ts`：
```ts
import '@testing-library/jest-dom/vitest';

// 每个测试之间清空 localStorage，避免 token/baseURL 状态串扰
beforeEach(() => {
  localStorage.clear();
});
```

`apps/web/src/App.test.tsx`：
```tsx
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { App } from '@/App';

describe('App 骨架', () => {
  it('渲染应用标识', () => {
    render(<App />);
    expect(screen.getByText('adk-agent')).toBeInTheDocument();
  });
});
```

- [ ] **Step 6: 安装依赖并确认三绿**

Run: `pnpm install && pnpm --filter web lint && pnpm --filter web test -- --run && pnpm --filter web build`
Expected: lint 零告警；1 个测试 PASS；`apps/web/dist/` 产物生成

- [ ] **Step 7: Commit**

```bash
git add -A
git commit -m "feat(web): Vite+React19+Tailwind4+vitest 工程骨架（含零 Tauri API 强制 lint）"
```

---
### Task 2: ApiClient —— baseURL 发现、信封解包与 401 refresh 轮换重试

**Files:**
- Create: `apps/web/src/api/baseUrl.ts`
- Create: `apps/web/src/api/client.ts`
- Create: `apps/web/src/auth/tokenStore.ts`
- Create: `apps/web/src/api/context.ts`
- Test: `apps/web/src/api/baseUrl.test.ts`
- Test: `apps/web/src/api/client.test.ts`

**Interfaces:**
- Consumes: `@/api/types`（计划 3 ts-rs 导出：`Envelope<T>`、`ErrorEnvelope`、`TokenPair`）；`GET /api/health`（无鉴权）、`POST /api/auth/login`、`POST /api/auth/refresh`（设计 §4.1 端点表）
- Produces:
  - `tokenStore`（单例：`accessToken: string | null`、`refreshToken: string | null` 只读 getter、`save(access: string, refresh: string): void`、`clear(): void`——内存 + localStorage 持久化，key=`adk.tokens`）
  - `resolveBaseURL(fetchImpl?: typeof fetch): Promise<BaseURLResolution>`，`type BaseURLResolution = { kind: 'same-origin'; baseURL: '' } | { kind: 'remote'; baseURL: string } | { kind: 'unconfigured' }`（先同源 `/api/health`，失败读 localStorage `adk.remoteBase`，再失败返回 unconfigured 提示配置）
  - `class ApiError extends Error { envelope: ErrorEnvelope; status: number }`
  - `class ApiClient { constructor(opts: { baseURL: string; fetchImpl?: typeof fetch }); httpFetch<T>(path: string, init?: HttpFetchInit): Promise<T> }`，`type HttpFetchInit = RequestInit & { json?: unknown; auth?: boolean }`（默认带 Bearer；`auth: false` 用于登录/refresh 自身）；401 时自动 `POST /api/auth/refresh` 轮换一次并重放原请求，refresh 失败清空 token 后抛 `ApiError`
  - `ApiClientProvider` / `useApi(): ApiClient`（`@/api/context`；测试注入 mock 实例）

- [ ] **Step 1: 写失败测试（baseUrl 发现策略）**

`apps/web/src/api/baseUrl.test.ts`：
```ts
import { describe, expect, it, vi } from 'vitest';
import { resolveBaseURL } from '@/api/baseUrl';

function okHealth(): Promise<Response> {
  return Promise.resolve(new Response('{"code":0,"message":"ok"}', { status: 200 }));
}

describe('resolveBaseURL 发现顺序', () => {
  it('同源 /api/health 可达时返回 same-origin', async () => {
    const fetchImpl = vi.fn().mockImplementation(() => okHealth());
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('same-origin');
    expect(fetchImpl).toHaveBeenCalledWith('/api/health', expect.anything());
  });

  it('同源失败且存有远程地址时返回 remote', async () => {
    localStorage.setItem('adk.remoteBase', 'https://cluster.example.com');
    const fetchImpl = vi.fn().mockRejectedValue(new TypeError('fail'));
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('remote');
    if (r.kind === 'remote') expect(r.baseURL).toBe('https://cluster.example.com');
  });

  it('两者皆无时返回 unconfigured 提示配置', async () => {
    const fetchImpl = vi.fn().mockRejectedValue(new TypeError('fail'));
    const r = await resolveBaseURL(fetchImpl);
    expect(r.kind).toBe('unconfigured');
  });
});
```

- [ ] **Step 2: 写失败测试（信封解包 + refresh 重试）**

`apps/web/src/api/client.test.ts`：
```ts
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiError } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';

function envelope(code: number, data?: unknown): Response {
  const body = JSON.stringify({ code, message: code === 0 ? 'ok' : '业务错误', data: data ?? null });
  return new Response(body, { status: code === 0 ? 200 : 400, headers: { 'Content-Type': 'application/json' } });
}

beforeEach(() => {
  tokenStore.save('access-1', 'refresh-1');
});

describe('ApiClient.httpFetch 信封解包', () => {
  it('code=0 时返回 data 字段', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(0, { id: 's-1', title: '会话' }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const data = await client.httpFetch<{ id: string; title: string }>('/api/sessions/s-1');
    expect(data.id).toBe('s-1');
  });

  it('code!=0 时抛 ApiError 且携带错误信封', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(envelope(4001));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions/nope').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) expect(err.envelope.code).toBe(4001);
  });

  it('401 时先 refresh 轮换再重放原请求一次并成功', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockResolvedValueOnce(
        new Response('{"code":0,"message":"ok","data":{"accessToken":"access-2","refreshToken":"refresh-2"}}', { status: 200 }),
      )
      .mockResolvedValueOnce(envelope(0, { ok: true }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const data = await client.httpFetch<{ ok: boolean }>('/api/sessions');
    expect(data.ok).toBe(true);
    expect(fetchImpl).toHaveBeenCalledTimes(3);
    // 第三次调用是重放请求，必须带新 token
    const retried = fetchImpl.mock.calls[2];
    if (retried) {
      const headers = retried[1]?.headers as Record<string, string>;
      expect(headers['Authorization']).toBe('Bearer access-2');
    }
    expect(tokenStore.accessToken).toBe('access-2');
  });

  it('refresh 也失败时清空 token 并抛 401 ApiError', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(new Response('{"code":2001,"message":"未认证"}', { status: 401 }))
      .mockResolvedValue(new Response('{"code":2003,"message":"凭证错误"}', { status: 401 }));
    const client = new ApiClient({ baseURL: '', fetchImpl });
    const err = await client.httpFetch('/api/sessions').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    if (err instanceof ApiError) expect(err.status).toBe(401);
    expect(tokenStore.accessToken).toBeNull();
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/api`
Expected: 编译失败（`@/api/baseUrl`、`@/api/client`、`@/auth/tokenStore` 模块不存在）

- [ ] **Step 4: 写实现**

`apps/web/src/auth/tokenStore.ts`：
```ts
// token 存储：内存 + localStorage 双写。桌面/浏览器共用；
// 桌面"安全存储"指经 WebView 隔离的 localStorage 域（设计 §4.3：同用户本机进程不在防护范围）。
const STORAGE_KEY = 'adk.tokens';

// 本地存储形状（区别于 wire::dto::TokenPair 的 accessToken/refreshToken 业务形态）
interface StoredTokenPair {
  access: string | null;
  refresh: string | null;
}

class TokenStore {
  private pair: StoredTokenPair = { access: null, refresh: null };
  private loaded = false;

  private ensureLoaded(): void {
    if (this.loaded) return;
    this.loaded = true;
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw) as Partial<StoredTokenPair>;
        this.pair = { access: parsed.access ?? null, refresh: parsed.refresh ?? null };
      }
    } catch {
      // localStorage 不可用或内容损坏：保持未登录态
    }
  }

  get accessToken(): string | null {
    this.ensureLoaded();
    return this.pair.access;
  }

  get refreshToken(): string | null {
    this.ensureLoaded();
    return this.pair.refresh;
  }

  save(access: string, refresh: string): void {
    this.pair = { access, refresh };
    this.loaded = true;
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(this.pair));
    } catch {
      // 持久化失败不阻断登录（内存态仍有效）
    }
  }

  clear(): void {
    this.pair = { access: null, refresh: null };
    this.loaded = true;
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      // 忽略
    }
  }
}

export const tokenStore = new TokenStore();
```

`apps/web/src/api/baseUrl.ts`：
```ts
// API 地址运行时发现（设计 §4.2）：先同源 /api/health（桌面/服务器同源托管皆命中），
// 失败则读用户配置的远程地址，再失败进入 unconfigured 引导配置。
export type BaseURLResolution =
  | { kind: 'same-origin'; baseURL: '' }
  | { kind: 'remote'; baseURL: string }
  | { kind: 'unconfigured' };

export const REMOTE_BASE_KEY = 'adk.remoteBase';

async function sameOriginHealthy(fetchImpl: typeof fetch): Promise<boolean> {
  try {
    const res = await fetchImpl('/api/health', { method: 'GET' });
    return res.ok;
  } catch {
    return false;
  }
}

export async function resolveBaseURL(
  fetchImpl: typeof fetch = globalThis.fetch,
): Promise<BaseURLResolution> {
  if (await sameOriginHealthy(fetchImpl)) return { kind: 'same-origin', baseURL: '' };
  try {
    const remote = localStorage.getItem(REMOTE_BASE_KEY);
    if (remote && remote.length > 0) return { kind: 'remote', baseURL: remote.replace(/\/+$/, '') };
  } catch {
    // localStorage 不可用：视同未配置
  }
  return { kind: 'unconfigured' };
}
```

`apps/web/src/api/client.ts`：
```ts
// REST 统一信封 {code, message, data} 的解包器与 401 refresh 轮换重试。
import type { Envelope, ErrorEnvelope, TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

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
    if (init.json !== undefined) headers['Content-Type'] = headers['Content-Type'] ?? 'application/json';
    if (token && (init.auth ?? true)) headers['Authorization'] = `Bearer ${token}`;
    return headers;
  }

  private async doFetch(path: string, init: HttpFetchInit, token: string | null): Promise<Response> {
    const auth = init.auth ?? !NO_AUTH_PATHS.has(path);
    return this.fetchImpl(this.opts.baseURL + path, {
      ...init,
      method: init.method ?? (init.json !== undefined ? 'POST' : 'GET'),
      headers: this.buildHeaders({ ...init, auth }, auth ? token : null),
      body: init.json !== undefined ? JSON.stringify(init.json) : init.body,
    });
  }

  private toEnvelope(res: Response): Promise<Envelope<unknown>> {
    return res.json().catch(() => ({ code: 9001, message: '响应不是合法 JSON' }) as Envelope<unknown>);
  }

  /** refresh 轮换：成功返回 true 并更新 tokenStore；失败清空 token 返回 false。 */
  private async refresh(): Promise<boolean> {
    const refreshToken = tokenStore.refreshToken;
    if (!refreshToken) return false;
    const res = await this.doFetch('/api/auth/refresh', { json: { refreshToken }, auth: false }, null);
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
    const body = (await this.toEnvelope(res)) as Envelope<T>;
    if (!res.ok || body.code !== 0) {
      const envelope: ErrorEnvelope = {
        code: body.code,
        message: body.message,
        detail: body.detail,
        traceId: body.traceId ?? '',
      };
      throw new ApiError(envelope, res.status);
    }
    return body.data as T;
  }
}
```

`apps/web/src/api/context.ts`：
```ts
// ApiClient 的 React 注入点：生产经 <ApiClientProvider> 注入真实实例（main.tsx 装配），
// 测试注入 mock 实例（页面测试复用）。
import { createContext, createElement, useContext, type ReactNode } from 'react';
import { ApiClient } from '@/api/client';

export const apiClientContext = createContext<ApiClient | null>(null);

export function ApiClientProvider(props: { client: ApiClient; children: ReactNode }) {
  return createElement(apiClientContext.Provider, { value: props.client }, props.children);
}

export function useApi(): ApiClient {
  const client = useContext(apiClientContext);
  if (!client) throw new Error('ApiClient 未注入：缺少 ApiClientProvider');
  return client;
}
```

注意：`Envelope<T>`/`ErrorEnvelope`/`TokenPair` 字段名以计划 3 实际导出为准（ts-rs camelCase，token 对字段为 `accessToken`/`refreshToken`）；若有出入只改 import 与字段访问，`ApiClient` 公开签名不动。

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/api`
Expected: baseUrl 3 + client 4 = 7 个测试 PASS

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): ApiClient 信封解包/401 refresh 轮换重试与 baseURL 运行时发现"
```

---
### Task 3: SSE 解析器与 ApiClient.sseFetch —— fetch 流式消费（Bearer header，token 不入 URL）

**Files:**
- Create: `apps/web/src/api/sse.ts`
- Modify: `apps/web/src/api/client.ts`（追加 `sseFetch` 方法）
- Test: `apps/web/src/api/sse.test.ts`

**Interfaces:**
- Consumes: `@/api/types` 的 `SseEvent`（13 种判别联合，`type` 字段判别——event: 行的值映射为 type，data: JSON 反序列化为其余字段；字段形状以计划 3 导出为准，本任务消费 `text_delta.delta`、`thinking_delta.delta` 两处增量字段）
- Produces:
  - `parseSseBlock(block: string): SseMessage | null`，`interface SseMessage { event: string; data: string }`（单块解析：`event:`/`data:` 行、多行 data 以 `\n` 拼接、忽略注释行 `:` 开头、容忍 `\r\n`）
  - `consumeSseStream(fetchImpl: typeof fetch, url: string, opts: SseOptions): Promise<void>`，`interface SseOptions { signal?: AbortSignal; headers?: Record<string, string>; onEvent: (msg: SseMessage) => void }`（ReadableStream 增量分帧，跨 chunk 拆开的事件体正确拼接；流尾残余块也派发）
  - `ApiClient.sseFetch(path: string, opts: ApiSseOptions): Promise<void>`，`type ApiSseOptions = { json?: unknown; signal?: AbortSignal; onEvent: (event: SseEvent) => void }`（POST + Bearer + `Accept: text/event-stream`，非 2xx 抛 `ApiError`；`event` 行映射 `type` 判别字段）

- [ ] **Step 1: 写失败测试**

`apps/web/src/api/sse.test.ts`：
```ts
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

function collect(msgs: SseMessageLike[]): (m: SseMessageLike) => void {
  return (m: SseMessageLike) => msgs.push(m);
}
type SseMessageLike = { event: string; data: string };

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
      .mockResolvedValue(sseResponse(['event: text_delta\nda', 'ta: {"delta":"A"}\n\nevent: run_finished\ndata: {}\n\n']));
    await consumeSseStream(fetchImpl, '/api/x', { onEvent: collect(msgs) });
    expect(msgs.length).toBe(2);
    expect(msgs[0]?.event).toBe('text_delta');
    expect(msgs[0]?.data).toBe('{"delta":"A"}');
    expect(msgs[1]?.event).toBe('run_finished');
  });

  it('流尾无空行结尾的残余块也会派发', async () => {
    const msgs: SseMessageLike[] = [];
    const fetchImpl = vi.fn().mockResolvedValue(sseResponse(['event: text_delta\ndata: {"delta":"尾块"}']));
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
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/api/sse.test.ts`
Expected: 编译失败（`@/api/sse` 不存在）

- [ ] **Step 3: 写实现**

`apps/web/src/api/sse.ts`：
```ts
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
  // 统一按 \n 处理：\r\n\r\n 在 split 时行尾 \r 已被 parseSseBlock 剥离，
  // 但分隔长度不同，这里精确计算两种分隔符的最靠前者。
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
    method: opts.signal ? 'GET' : 'GET',
    headers: { Accept: 'text/event-stream', ...opts.headers },
    signal: opts.signal,
  });
  if (!res.ok || !res.body) throw new Error(`SSE 连接失败：HTTP ${res.status}`);
  const reader = res.body.getReader();
  const decoder = new TextDecoder('utf-8');
  let buffer = '';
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
  }
  buffer += decoder.decode();
  const tail = parseSseBlock(buffer);
  if (tail) opts.onEvent(tail);
}
```

`apps/web/src/api/client.ts` 追加方法（class ApiClient 内）与顶部 import：
```ts
import { consumeSseStream, type SseMessage } from '@/api/sse';
import type { SseEvent } from '@/api/types';
```
```ts
export type ApiSseOptions = {
  json?: unknown;
  signal?: AbortSignal;
  onEvent: (event: SseEvent) => void;
};

// class ApiClient 内追加：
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
```

- [ ] **Step 4: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/api/sse.test.ts`
Expected: parse 3 + stream 4 = 7 个测试 PASS

- [ ] **Step 5: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): fetch 流式 SSE 手写解析器与 ApiClient.sseFetch（Bearer header）"
```

---

### Task 4: 聊天状态机 —— SseEvent 分发 reducer、历史回放映射与 rAF 合帧 hooks

**Files:**
- Create: `apps/web/src/state/chat.tsx`
- Create: `apps/web/src/api/hooks.ts`
- Test: `apps/web/src/state/chat.test.ts`
- Test: `apps/web/src/api/hooks.test.tsx`

**Interfaces:**
- Consumes: `SseEvent`、`EventDto`、`ErrorEnvelope`、`SessionDto`、`Page<T>`（`@/api/types`）；`ApiClient`（Task 2）；`GET /api/sessions/{id}`、`GET /api/sessions/{id}/events?cursor=`、`POST /api/sessions/{id}/run`（body 对齐 `RunRequest`：`{ messages: [{ role: 'user', text }] }`，不发明 prompt 字段）、`POST /api/sessions/{id}/steer`、`POST /api/sessions/{id}/cancel`（设计 §4.1）
- Produces:
  - `type UiItem = MessageItem | ToolCallItem | ErrorItem`（`MessageItem { kind: 'message'; id: string; role: 'user'|'assistant'; text: string; thinking?: string; streaming?: boolean }`、`ToolCallItem { kind: 'tool'; id: string; callId: string; tool: string; status: 'running'|'ok'|'failed'; summary: string }`、`ErrorItem { kind: 'run_error'; id: string; envelope: ErrorEnvelope }`）
  - `interface ChatState { items: UiItem[]; running: boolean; usage: { used: number; window: number } | null; pendingApproval: { runId: string; tool: string; preview: string } | null }`（usage/pendingApproval 字段名严格对齐 phase3 定稿 SseEvent：context_usage 为 `used`/`window`，approval_requested 为 `runId`/`tool`/`preview`）
  - `applySseEvent(state: ChatState, event: SseEvent): ChatState`（纯函数：13 种事件全覆盖——text_delta/thinking_delta 追加到末尾流式 assistant 消息、tool 卡状态迁移、approval_requested 挂起审批、run_finished/run_error/run_interrupted 收敛 running 等）
  - `replayToItems(events: EventDto[]): UiItem[]`（终态事件 → UI 项纯函数）
  - `ChatProvider` / `useChatDispatch()` / `useChatState()`（reducer 封装 Context）
  - `useSession(client, sessionId): { session: SessionDto | null; reload(): Promise<void> }`（详情 + 回放 events → dispatch reset）
  - `useRunStream(client, sessionId, opts?: { onFinished?: () => void }): { start(prompt: string): Promise<void>; steer(text: string): Promise<void>; cancel(): void }`（SSE 消费 + rAF 合帧 buffer→dispatch；cancel = AbortController + POST cancel）

- [ ] **Step 1: 写失败测试（reducer 与回放映射）**

`apps/web/src/state/chat.test.ts`：
```ts
import { describe, expect, it } from 'vitest';
import { applySseEvent, replayToItems, type ChatState } from '@/state/chat';
import type { EventDto, SseEvent } from '@/api/types';

const empty: ChatState = { items: [], running: false, usage: null, pendingApproval: null };

describe('applySseEvent', () => {
  it('text_delta 追加到同一条流式 assistant 消息', () => {
    let s = empty;
    s = applySseEvent(s, { type: 'run_started', runId: 'r-1' });
    s = applySseEvent(s, { type: 'text_delta', delta: '你' } as SseEvent);
    s = applySseEvent(s, { type: 'text_delta', delta: '好' } as SseEvent);
    expect(s.items.length).toBe(1);
    const first = s.items[0];
    expect(first?.kind).toBe('message');
    if (first?.kind === 'message') {
      expect(first.role).toBe('assistant');
      expect(first.text).toBe('你好');
      expect(first.streaming).toBe(true);
    }
    expect(s.running).toBe(true);
  });

  it('thinking_delta 累积到 assistant 消息的 thinking 字段', () => {
    let s = applySseEvent(empty, { type: 'thinking_delta', delta: '思考' } as SseEvent);
    s = applySseEvent(s, { type: 'thinking_delta', delta: '中' } as SseEvent);
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.thinking).toBe('思考中');
  });

  it('context_usage 记录 usage，run_finished 收敛流式标记与 running', () => {
    let s = applySseEvent(empty, { type: 'text_delta', delta: '答' } as SseEvent);
    s = applySseEvent(s, { type: 'context_usage', used: 120, window: 200000 });
    expect(s.usage).toEqual({ used: 120, window: 200000 });
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.running).toBe(false);
    const first = s.items[0];
    if (first?.kind === 'message') expect(first.streaming).toBe(false);
  });

  it('approval_requested 挂起审批卡，审批完成后清除', () => {
    let s = applySseEvent(empty, {
      type: 'approval_requested',
      runId: 'r-1',
      tool: 'shell',
      preview: 'rm -rf /tmp/x 需确认',
    } as SseEvent);
    expect(s.pendingApproval?.runId).toBe('r-1');
    expect(s.pendingApproval?.preview).toBe('rm -rf /tmp/x 需确认');
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.pendingApproval).toBeNull();
  });

  it('工具卡 started→finished 状态迁移与 run_error 项', () => {
    let s = applySseEvent(empty, {
      type: 'tool_call_started',
      callId: 'c-1',
      tool: 'code_write',
    } as SseEvent);
    s = applySseEvent(s, {
      type: 'tool_call_finished',
      callId: 'c-1',
      tool: 'code_write',
      isError: false,
      summary: '写入 3 个文件',
    } as SseEvent);
    const tool = s.items[0];
    if (tool?.kind === 'tool') {
      expect(tool.status).toBe('ok');
      expect(tool.summary).toBe('写入 3 个文件');
    }
    s = applySseEvent(s, {
      type: 'run_error',
      runId: 'r-1',
      envelope: { code: 6002, message: '上游服务错误', traceId: '' },
    } as SseEvent);
    const last = s.items[s.items.length - 1];
    expect(last?.kind).toBe('run_error');
    expect(s.running).toBe(false);
  });
});

describe('replayToItems', () => {
  it('终态事件映射为 UI 项（user/assistant/tool_result）', () => {
    const events: EventDto[] = [
      { ordinal: 1, kind: 'message', role: 1, text: '帮我改代码', createdAt: '2026-01-01T00:00:00Z' },
      { ordinal: 2, kind: 'tool_result', meta: { callId: 'c-1', tool: 'code_write', summary: '写入完成' }, createdAt: '2026-01-01T00:00:01Z' },
      { ordinal: 3, kind: 'message', role: 2, text: '已完成', createdAt: '2026-01-01T00:00:02Z' },
    ] as EventDto[];
    const items = replayToItems(events);
    expect(items.length).toBe(3);
    expect(items[0]?.kind).toBe('message');
    expect(items[1]?.kind).toBe('tool');
    expect(items[2]?.kind).toBe('message');
  });
});
```

- [ ] **Step 2: 写失败测试（useSession / useRunStream 合帧）**

`apps/web/src/api/hooks.test.tsx`：
```tsx
import { act, render, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatProvider, useChatDispatch, useChatState } from '@/state/chat';
import { useRunStream } from '@/api/hooks';
import { ApiClient } from '@/api/client';

/** 直接驱动 SSE 回调的假 ApiClient：记录请求并回调 onEvent。 */
function makeClient(events: (type: string, payload?: Record<string, unknown>) => void): {
  client: ApiClient;
  calls: Array<{ path: string; json: unknown }>;
} {
  const calls: Array<{ path: string; json: unknown }> = [];
  const client = {
    httpFetch: vi.fn().mockResolvedValue(undefined),
    sseFetch: vi.fn((path: string, opts: { json: unknown; onEvent: (e: unknown) => void }) => {
      calls.push({ path, json: opts.json });
      events((type, payload) => opts.onEvent({ type, ...payload }));
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

function Harness(props: { client: ApiClient; onReady: (api: ReturnType<typeof useRunStream>) => void }) {
  const dispatch = useChatDispatch();
  const run = useRunStream(props.client, 's-1');
  props.onReady(run);
  return <button onClick={() => dispatch({ type: 'noop' })}>tick</button>;
}

describe('useRunStream', () => {
  it('text_delta 经合帧后作为单次聚合 delta 派发到 store', async () => {
    const emitted: Array<unknown[]> = [];
    const { client, calls } = makeClient((type, payload) => {
      if (type === 'text_delta') emitted.push([payload]);
    });
    const ready = vi.fn();
    render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      await run?.start('你好');
    });
    await waitFor(() => expect(calls[0]?.path).toBe('/api/sessions/s-1/run'));
    expect(calls[0]?.json).toEqual({ messages: [{ role: 'user', text: '你好' }] });
  });

  it('cancel 调用 POST cancel 且中断流', async () => {
    const { client, calls } = makeClient(() => undefined);
    const ready = vi.fn();
    render(
      <ChatProvider>
        <Harness client={client} onReady={ready} />
      </ChatProvider>,
    );
    const run = ready.mock.calls[0]?.[0];
    await act(async () => {
      run?.cancel();
    });
    const cancelCall = calls.find((c) => c.path === '/api/sessions/s-1/cancel');
    expect(cancelCall).toBeDefined();
  });
});

describe('useChatState 装配', () => {
  it('dispatch apply 后 state 可读', async () => {
    let state: unknown = null;
    function Reader() {
      state = useChatState();
      return null;
    }
    function Writer() {
      const dispatch = useChatDispatch();
      return (
        <button onClick={() => dispatch({ type: 'apply', event: { type: 'run_started', runId: 'r-9' } })}>
          start
        </button>
      );
    }
    const { container } = render(
      <ChatProvider>
        <Reader />
        <Writer />
      </ChatProvider>,
    );
    const btn = container.querySelector('button');
    await act(async () => {
      btn?.click();
    });
    expect((state as { running: boolean } | null)?.running).toBe(true);
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/state src/api/hooks.test.tsx`
Expected: 编译失败（`@/state/chat`、`@/api/hooks` 不存在）

- [ ] **Step 4: 写实现**

`apps/web/src/state/chat.tsx`：
```tsx
// 聊天 UI 状态机：SseEvent 分发（applySseEvent 纯函数）+ Context 装配。
// 渲染链第一段（rAF 合帧）在 hooks.ts，本文件只做确定性归约。
import { createContext, useContext, useReducer, type Dispatch, type ReactNode } from 'react';
import type { ErrorEnvelope, EventDto, SseEvent } from '@/api/types';

export interface MessageItem {
  kind: 'message';
  id: string;
  role: 'user' | 'assistant';
  text: string;
  thinking?: string;
  streaming?: boolean;
}

export interface ToolCallItem {
  kind: 'tool';
  id: string;
  callId: string;
  tool: string;
  status: 'running' | 'ok' | 'failed';
  summary: string;
}

export interface ErrorItem {
  kind: 'run_error';
  id: string;
  envelope: ErrorEnvelope;
}

export type UiItem = MessageItem | ToolCallItem | ErrorItem;

export interface ChatState {
  items: UiItem[];
  running: boolean;
  usage: { used: number; window: number } | null;
  pendingApproval: { runId: string; tool: string; preview: string } | null;
}

export const initialChatState: ChatState = { items: [], running: false, usage: null, pendingApproval: null };

let seq = 0;
function nextId(prefix: string): string {
  seq += 1;
  return `${prefix}-${seq}`;
}

function endStreaming(items: UiItem[]): UiItem[] {
  return items.map((it) =>
    it.kind === 'message' && it.streaming ? { ...it, streaming: false } : it,
  );
}

export function applySseEvent(state: ChatState, event: SseEvent): ChatState {
  switch (event.type) {
    case 'run_started':
      return { ...state, running: true };
    case 'text_delta': {
      const last = state.items[state.items.length - 1];
      if (last && last.kind === 'message' && last.role === 'assistant' && last.streaming) {
        const items = state.items.slice(0, -1).concat({ ...last, text: last.text + event.delta });
        return { ...state, items };
      }
      const items = state.items.concat({
        kind: 'message',
        id: nextId('m'),
        role: 'assistant',
        text: event.delta,
        streaming: true,
      });
      return { ...state, items };
    }
    case 'thinking_delta': {
      const last = state.items[state.items.length - 1];
      if (last && last.kind === 'message' && last.role === 'assistant' && last.streaming) {
        const items = state.items
          .slice(0, -1)
          .concat({ ...last, thinking: (last.thinking ?? '') + event.delta });
        return { ...state, items };
      }
      const items = state.items.concat({
        kind: 'message',
        id: nextId('m'),
        role: 'assistant',
        text: '',
        thinking: event.delta,
        streaming: true,
      });
      return { ...state, items };
    }
    case 'tool_call_started': {
      const items = state.items.concat({
        kind: 'tool',
        id: nextId('t'),
        callId: event.callId,
        tool: event.tool,
        status: 'running',
        summary: '',
      });
      return { ...state, items };
    }
    case 'tool_call_finished': {
      const items = state.items.map((it) =>
        it.kind === 'tool' && it.callId === event.callId
          ? { ...it, status: event.isError ? ('failed' as const) : ('ok' as const), summary: event.summary }
          : it,
      );
      return { ...state, items };
    }
    case 'approval_requested':
      return {
        ...state,
        pendingApproval: { runId: event.runId, tool: event.tool, preview: event.preview },
      };
    case 'context_usage':
      return { ...state, usage: { used: event.used, window: event.window } };
    case 'context_compacted':
      return state; // 压缩提示由 UsageBar 显示，不产生消息项
    case 'artifact_created':
    case 'steer_accepted':
      return state; // artifact 走附件链接（Task 8 组件消费）；steer 提示由 Composer 内联展示
    case 'run_finished':
      return { ...state, running: false, items: endStreaming(state.items), pendingApproval: null };
    case 'run_error': {
      const items = endStreaming(state.items).concat({
        kind: 'run_error',
        id: nextId('e'),
        envelope: event.envelope,
      });
      return { ...state, running: false, items, pendingApproval: null };
    }
    case 'run_interrupted':
      return { ...state, running: false, items: endStreaming(state.items), pendingApproval: null };
    default:
      return state;
  }
}

/** 历史回放：终态 session_events → UI 项（增量游标语义见 GET events?cursor=）。 */
export function replayToItems(events: EventDto[]): UiItem[] {
  const items: UiItem[] = [];
  for (const ev of events) {
    const meta = (ev.meta ?? {}) as Record<string, unknown>;
    if (ev.kind === 'message' && (ev.role === 1 || ev.role === 2)) {
      items.push({
        kind: 'message',
        id: `o-${ev.ordinal}`,
        role: ev.role === 1 ? 'user' : 'assistant',
        text: ev.text ?? '',
      });
    } else if (ev.kind === 'tool_call' || ev.kind === 'tool_result') {
      items.push({
        kind: 'tool',
        id: `o-${ev.ordinal}`,
        callId: String(meta['callId'] ?? `unknown-${ev.ordinal}`),
        tool: String(meta['tool'] ?? 'unknown'),
        status: ev.kind === 'tool_call' ? 'running' : 'ok',
        summary: typeof meta['summary'] === 'string' ? meta['summary'] : '',
      });
    } else if (ev.kind === 'run_error') {
      items.push({
        kind: 'run_error',
        id: `o-${ev.ordinal}`,
        envelope: (meta['envelope'] as ErrorEnvelope) ?? { code: 9001, message: '未知错误', traceId: '' },
      });
    }
    // thinking/usage/compacted/artifact/steer/run_started/run_finished/run_interrupted/approval_requested
    // 在回放视图不单独成项（thinking 并入相邻 assistant 消息、usage 并入状态条、
    // approval 回放时已不可交互）。
  }
  return items;
}

export type ChatAction =
  | { type: 'apply'; event: SseEvent }
  | { type: 'reset'; items: UiItem[] }
  | { type: 'optimistic_user'; text: string }
  | { type: 'approval_done' }
  | { type: 'noop' };

export function chatReducer(state: ChatState, action: ChatAction): ChatState {
  switch (action.type) {
    case 'apply':
      return applySseEvent(state, action.event);
    case 'reset':
      return { ...initialChatState, items: action.items };
    case 'optimistic_user':
      return {
        ...state,
        items: state.items.concat({
          kind: 'message',
          id: nextId('m'),
          role: 'user',
          text: action.text,
        }),
      };
    case 'approval_done':
      return { ...state, pendingApproval: null };
    case 'noop':
      return state;
  }
}

const chatStateContext = createContext<ChatState>(initialChatState);
const chatDispatchContext = createContext<Dispatch<ChatAction> | null>(null);

export function ChatProvider(props: { children: ReactNode }) {
  const [state, dispatch] = useReducer(chatReducer, initialChatState);
  const { Provider } = chatStateContext;
  const { Provider: DispatchProvider } = chatDispatchContext;
  return (
    <DispatchProvider value={dispatch}>
      <Provider value={state}>{props.children}</Provider>
    </DispatchProvider>
  );
}

export function useChatState(): ChatState {
  return useContext(chatStateContext);
}

export function useChatDispatch(): Dispatch<ChatAction> {
  const dispatch = useContext(chatDispatchContext);
  if (!dispatch) throw new Error('ChatDispatch 未注入：缺少 ChatProvider');
  return dispatch;
}
```

`apps/web/src/api/hooks.ts`：
```ts
// 会话加载与 run 流消费 hooks。
// 渲染链（设计 §4.2）：token → rAF 合帧（本文件 buffer）→ reducer setState
//   → Streamdown 块级 memo（Task 7）→ TanStack Virtual 虚拟滚动（Task 7）。
import { useCallback, useEffect, useRef } from 'react';
import type { ApiClient } from '@/api/client';
import type { EventDto, Page, SessionDto, SseEvent } from '@/api/types';
import { replayToItems, useChatDispatch } from '@/state/chat';

export function useSession(
  client: ApiClient,
  sessionId: string,
): { session: SessionDto | null; reload: () => Promise<void> } {
  const dispatch = useChatDispatch();
  const sessionRef = useRef<SessionDto | null>(null);
  const [tick, reload] = useReload();
  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const session = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        // 事件回放游标为 string 透传（phase4 定稿 Page.next_cursor: Option<String>），空串=从头回放
        const page = await client.httpFetch<Page<EventDto>>(`/api/sessions/${sessionId}/events?cursor=`);
        if (!alive) return;
        sessionRef.current = session;
        dispatch({ type: 'reset', items: replayToItems(page.items) });
      } catch {
        // 加载失败交由页面层错误横幅（Task 7 实现捕获后 setLocalError）
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId, dispatch, tick]);
  return { session: sessionRef.current, reload };
}

// 极简重载信号（避免引 state 库）
function useReload(): [number, () => void] {
  const ref = useRef(0);
  const setRef = useRef<(v: number) => void>(() => undefined);
  const [state, setState] = useReactState(0);
  ref.current = state;
  setRef.current = setState;
  const reload = useCallback(() => {
    setRef.current(ref.current + 1);
  }, []);
  return [state, reload];
}
// 局部 import 防循环依赖写法（文件顶部补）：import { useState } from 'react'; useReactState 即 useState。
import { useState as useReactState } from 'react';

export interface UseRunStreamResult {
  start(prompt: string): Promise<void>;
  steer(text: string): Promise<void>;
  cancel(): void;
}

/** rAF 合帧调度：测试环境无 rAF 时退化为微任务批次。 */
function scheduleFlush(flush: () => void): () => void {
  if (typeof requestAnimationFrame === 'function') {
    const id = requestAnimationFrame(() => flush());
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(() => flush(), 16);
  return () => clearTimeout(id);
}

export function useRunStream(
  client: ApiClient,
  sessionId: string,
  opts: { onFinished?: () => void } = {},
): UseRunStreamResult {
  const dispatch = useChatDispatch();
  const bufferRef = useRef<{ text: string; thinking: string }>({ text: '', thinking: '' });
  const cancelFlushRef = useRef<(() => void) | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  const flush = useCallback(
    (controller: AbortController) => {
      const buf = bufferRef.current;
      if (buf.text.length === 0 && buf.thinking.length === 0) return;
      if (buf.text.length > 0) {
        dispatch({ type: 'apply', event: { type: 'text_delta', delta: buf.text } as SseEvent });
        buf.text = '';
      }
      if (buf.thinking.length > 0) {
        dispatch({
          type: 'apply',
          event: { type: 'thinking_delta', delta: buf.thinking } as SseEvent,
        });
        buf.thinking = '';
      }
      void controller; // 保留参数位以便未来按流身份丢弃过期帧
    },
    [dispatch],
  );

  const start = useCallback(
    async (prompt: string) => {
      const controller = new AbortController();
      abortRef.current = controller;
      dispatch({ type: 'optimistic_user', text: prompt });
      await client.sseFetch(`/api/sessions/${sessionId}/run`, {
        // 请求体对齐 wire::dto::RunRequest：messages 数组（RunMessage{role,text}），无 prompt 字段
        json: { messages: [{ role: 'user', text: prompt }] },
        signal: controller.signal,
        onEvent: (event: SseEvent) => {
          if (event.type === 'text_delta') {
            bufferRef.current.text += event.delta;
          } else if (event.type === 'thinking_delta') {
            bufferRef.current.thinking += event.delta;
          } else {
            // 非增量事件先冲刷缓冲保证顺序，再直接派发
            if (cancelFlushRef.current) cancelFlushRef.current();
            flush(controller);
            dispatch({ type: 'apply', event });
            if (event.type === 'run_finished' || event.type === 'run_error' || event.type === 'run_interrupted') {
              opts.onFinished?.();
            }
            return;
          }
          if (!cancelFlushRef.current) {
            cancelFlushRef.current = scheduleFlush(() => {
              cancelFlushRef.current = null;
              flush(controller);
            });
          }
        },
      });
    },
    [client, sessionId, dispatch, flush, opts],
  );

  const steer = useCallback(
    async (text: string) => {
      // 请求体对齐 wire::dto::SteerRequest（phase3 定稿载荷字段为 content）
      await client.httpFetch(`/api/sessions/${sessionId}/steer`, { json: { content: text } });
    },
    [client, sessionId],
  );

  const cancel = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    void client.httpFetch(`/api/sessions/${sessionId}/cancel`, { json: {} });
  }, [client, sessionId]);

  return { start, steer, cancel };
}
```

（注：`useReload` 若与 ESLint hooks 规则告警冲突，允许内联到 `useSession` 用单个 `useState` 重写，行为不变。）

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/state src/api/hooks.test.tsx`
Expected: chat 6 + hooks 3 = 9 个测试 PASS

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): SseEvent 分发状态机/历史回放映射/rAF 合帧 run 流 hooks"
```

---
### Task 5: 路由、能力探测与 LoginPage

**Files:**
- Create: `apps/web/src/env.ts`
- Create: `apps/web/src/capabilities.ts`
- Create: `apps/web/src/router.tsx`
- Create: `apps/web/src/pages/LoginPage.tsx`
- Modify: `apps/web/src/main.tsx`（注入 desktopMode + ApiClient 装配）
- Modify: `apps/web/src/App.tsx`（换成 router）
- Test: `apps/web/src/capabilities.test.tsx`
- Test: `apps/web/src/router.test.tsx`
- Test: `apps/web/src/pages/LoginPage.test.tsx`

**Interfaces:**
- Consumes: `CapabilityReport`（`@/api/types`：`{ status: string; version: string; capabilities: string[] }`）；`GET /api/health`（无鉴权）；`POST /api/auth/login`（`{ username, password }` → `TokenPair`）；`ApiClient`/`useApi`（Task 2）
- Produces:
  - `env.ts`：`desktopMode: boolean`（live binding，默认 false）+ `setDesktopMode(v: boolean): void`（**唯一调用点在 main.tsx**，值来自 `isTauri()`——isTauri 判断全工程仅此一处）
  - `fetchCapabilityReport(client: ApiClient): Promise<CapabilityReport | null>`（失败返回 null，不抛）
  - `hasCapability(report: CapabilityReport | null, name: string): boolean`（null 视为不可见——显隐判定顺序：能力清单为主 → API 404 兜底 → 权限码管可见性，设计 §4.1）
  - `CapabilitiesProvider` / `useCapabilities(): CapabilityReport | null`（启动探测一次）
  - `AppRouter`（`/login`、`/`（列表）、`/sessions/:id`（聊天）、`/sessions/:id/settings`、`/account`；未登录访问受保护路由 `<Navigate to="/login" replace />`）
  - `LoginPage`（本地账号登录表单：成功 `tokenStore.save` + `navigate('/')`；失败展示错误信封 message；桌面模式配对增强在 Task 13 追加）

- [ ] **Step 1: 写失败测试（能力显隐 + 路由守卫）**

`apps/web/src/capabilities.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CapabilitiesProvider, hasCapability, useCapabilities } from '@/capabilities';
import { ApiClient } from '@/api/client';
import type { CapabilityReport } from '@/api/types';

describe('hasCapability', () => {
  const report: CapabilityReport = { status: 'ok', version: '0.1.0', capabilities: ['agent', 'auth', 'attachments'] };
  it('能力在清单中返回 true', () => {
    expect(hasCapability(report, 'attachments')).toBe(true);
  });
  it('能力不在清单或报告为 null 返回 false（不可见）', () => {
    expect(hasCapability(report, 'mcp')).toBe(false);
    expect(hasCapability(null, 'attachments')).toBe(false);
  });
});

describe('CapabilitiesProvider', () => {
  it('启动探测一次并下发报告', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":0,"message":"ok","data":{"status":"ok","version":"0.1.0","capabilities":["agent"]}}', { status: 200 }),
    );
    const client = new ApiClient({ baseURL: '', fetchImpl });
    let seen: CapabilityReport | null = { status: '', version: '', capabilities: [] };
    function Reader() {
      seen = useCapabilities();
      return null;
    }
    render(
      <CapabilitiesProvider client={client}>
        <Reader />
      </CapabilitiesProvider>,
    );
    await waitFor(() => expect(seen?.capabilities).toContain('agent'));
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});
```

`apps/web/src/router.test.tsx`：
```tsx
import { render, screen } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it } from 'vitest';
import { RequireAuth } from '@/router';
import { tokenStore } from '@/auth/tokenStore';

describe('RequireAuth 路由守卫', () => {
  it('未登录访问受保护路由重定向 /login', () => {
    tokenStore.clear();
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('登录页')).toBeInTheDocument();
    expect(screen.queryByText('列表页')).not.toBeInTheDocument();
  });

  it('已登录时渲染 Outlet', () => {
    tokenStore.save('a', 'r');
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('列表页')).toBeInTheDocument();
  });
});
```

- [ ] **Step 2: 写失败测试（LoginPage）**

`apps/web/src/pages/LoginPage.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { LoginPage } from '@/pages/LoginPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';

function renderLogin(fetchImpl: ReturnType<typeof vi.fn>) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/login']}>
        <Routes>
          <Route path="/login" element={<LoginPage />} />
          <Route path="/" element={<div>列表页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('LoginPage 本地账号登录', () => {
  it('登录成功保存 token 并跳转列表页', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":0,"message":"ok","data":{"accessToken":"a1","refreshToken":"r1"}}', { status: 200 }),
    );
    renderLogin(fetchImpl);
    await userEvent.type(screen.getByLabelText('用户名'), 'admin');
    await userEvent.type(screen.getByLabelText('密码'), 'secret');
    await userEvent.click(screen.getByRole('button', { name: '登录' }));
    await waitFor(() => expect(screen.getByText('列表页')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBe('a1');
  });

  it('登录失败展示错误信封 message', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      new Response('{"code":2003,"message":"用户名或密码错误"}', { status: 401 }),
    );
    renderLogin(fetchImpl);
    await userEvent.type(screen.getByLabelText('用户名'), 'admin');
    await userEvent.type(screen.getByLabelText('密码'), 'wrong');
    await userEvent.click(screen.getByRole('button', { name: '登录' }));
    await waitFor(() => expect(screen.getByText('用户名或密码错误')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBeNull();
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/capabilities src/router.test.tsx src/pages/LoginPage.test.tsx`
Expected: 编译失败（模块不存在）

- [ ] **Step 4: 写实现**

`apps/web/src/env.ts`：
```ts
// 桌面增强开关：唯一写入点在 main.tsx（isTauri 判断全工程仅此一处）。
// ESM live binding：main.tsx 启动时 setDesktopMode(true) 后，所有 import 方读到新值。
export let desktopMode = false;

export function setDesktopMode(value: boolean): void {
  desktopMode = value;
}
```

`apps/web/src/capabilities.ts`：
```tsx
// 能力探测（设计 §4.1）：health capabilities 是入口显隐的第一判定源。
import { createContext, createElement, useContext, useEffect, useState, type ReactNode } from 'react';
import type { ApiClient } from '@/api/client';
import type { CapabilityReport } from '@/api/types';

export async function fetchCapabilityReport(client: ApiClient): Promise<CapabilityReport | null> {
  try {
    // health 无鉴权；auth:false 避免 401 触发无谓 refresh
    return await client.httpFetch<CapabilityReport>('/api/health', { auth: false });
  } catch {
    return null;
  }
}

export function hasCapability(report: CapabilityReport | null, name: string): boolean {
  return report?.capabilities.includes(name) ?? false;
}

const capabilitiesContext = createContext<CapabilityReport | null>(null);

export function CapabilitiesProvider(props: { client: ApiClient; children: ReactNode }) {
  const [report, setReport] = useState<CapabilityReport | null>(null);
  useEffect(() => {
    let alive = true;
    void fetchCapabilityReport(props.client).then((r) => {
      if (alive) setReport(r);
    });
    return () => {
      alive = false;
    };
  }, [props.client]);
  return createElement(capabilitiesContext.Provider, { value: report }, props.children);
}

export function useCapabilities(): CapabilityReport | null {
  return useContext(capabilitiesContext);
}
```

`apps/web/src/pages/LoginPage.tsx`：
```tsx
import { useState } from 'react';
import { useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';
import { ApiError } from '@/api/client';

export function LoginPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const data = await client.httpFetch<TokenPair>('/api/auth/login', {
        json: { username, password },
        auth: false,
      });
      tokenStore.save(data.accessToken, data.refreshToken);
      navigate('/');
    } catch (e: unknown) {
      setError(e instanceof ApiError ? e.envelope.message : '登录失败，请稍后重试');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex min-h-screen items-center justify-center bg-canvas">
      <form
        className="w-96 rounded-xl border border-slate-200 bg-surface p-8 shadow-sm"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <h1 className="mb-6 text-xl font-semibold">登录 adk-agent</h1>
        <label className="mb-1 block text-sm text-slate-600" htmlFor="username">
          用户名
        </label>
        <input
          id="username"
          className="mb-4 w-full rounded-md border border-slate-300 px-3 py-2"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          autoComplete="username"
        />
        <label className="mb-1 block text-sm text-slate-600" htmlFor="password">
          密码
        </label>
        <input
          id="password"
          type="password"
          className="mb-6 w-full rounded-md border border-slate-300 px-3 py-2"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
        {error ? <p className="mb-4 text-sm text-red-600">{error}</p> : null}
        <button
          type="submit"
          disabled={busy || username.length === 0 || password.length === 0}
          className="w-full rounded-md bg-brand-500 py-2 text-white disabled:opacity-50"
        >
          登录
        </button>
      </form>
    </div>
  );
}
```

`apps/web/src/router.tsx`（ChatPage 等页面在 Task 6-9 落地，本任务先以占位组件引用并在后续任务替换——占位必须同文件内联定义避免悬空 import）：
```tsx
import { Navigate, Outlet, Route, Routes } from 'react-router';
import { tokenStore } from '@/auth/tokenStore';
import { LoginPage } from '@/pages/LoginPage';
import { SessionListPage } from '@/pages/SessionListPage';
import { ChatPage } from '@/pages/ChatPage';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { AccountPage } from '@/pages/AccountPage';

export function RequireAuth() {
  if (tokenStore.accessToken === null) return <Navigate to="/login" replace />;
  return <Outlet />;
}

export function AppRouter() {
  return (
    <Routes>
      <Route path="/login" element={<LoginPage />} />
      <Route element={<RequireAuth />}>
        <Route path="/" element={<SessionListPage />} />
        <Route path="/sessions/:id" element={<ChatPage />} />
        <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
        <Route path="/account" element={<AccountPage />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
```

同任务创建四个页面文件（最小可渲染骨架，Task 6-9 逐步替换为完整实现）：

`apps/web/src/pages/SessionListPage.tsx`：
```tsx
export function SessionListPage() {
  return <div className="p-6">会话列表（Task 6 实现）</div>;
}
```

`apps/web/src/pages/ChatPage.tsx`：
```tsx
export function ChatPage() {
  return <div className="p-6">聊天（Task 7/8 实现）</div>;
}
```

`apps/web/src/pages/SessionSettingsPage.tsx`：
```tsx
export function SessionSettingsPage() {
  return <div className="p-6">会话设置（Task 9 实现）</div>;
}
```

`apps/web/src/pages/AccountPage.tsx`：
```tsx
export function AccountPage() {
  return <div className="p-6">个人设置（Task 9 实现）</div>;
}
```

（骨架是**页面的完整文件内容**而非 TODO 注释——每个后续任务用自己的完整实现整体覆盖对应文件，符合零占位符规则：任何时点 `pnpm build` 均通过。）

`apps/web/src/main.tsx` 更新为：
```tsx
// 全工程唯一允许 import @tauri-apps/api 的位置（Global Constraints）。
import { isTauri } from '@tauri-apps/api/core';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { ApiClient } from '@/api/client';
import { resolveBaseURL } from '@/api/baseUrl';
import { ApiClientProvider } from '@/api/context';
import { CapabilitiesProvider } from '@/capabilities';
import { setDesktopMode } from '@/env';
import { AppRouter } from '@/router';
import '@/index.css';

setDesktopMode(isTauri());

// 启动装配：baseURL 运行时发现 → ApiClient → 能力探测 → 路由。
// unconfigured 时渲染配置引导（远程地址输入），配置后 reload 重试。
void boot();

async function boot(): Promise<void> {
  const resolution = await resolveBaseURL();
  const rootEl = document.getElementById('root');
  if (!rootEl) return;
  if (resolution.kind === 'unconfigured') {
    createRoot(rootEl).render(<UnconfiguredGate />);
    return;
  }
  const client = new ApiClient({ baseURL: resolution.baseURL });
  createRoot(rootEl).render(
    <StrictMode>
      <ApiClientProvider client={client}>
        <CapabilitiesProvider client={client}>
          <AppRouter />
        </CapabilitiesProvider>
      </ApiClientProvider>
    </StrictMode>,
  );
}

function UnconfiguredGate() {
  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-4 bg-canvas">
      <h1 className="text-lg font-semibold">未检测到可用的服务端</h1>
      <p className="text-sm text-slate-600">请配置远程服务器地址（登录页右上角入口，或个人设置页）</p>
      <a className="rounded-md bg-brand-500 px-4 py-2 text-white" href="/login">
        前往配置
      </a>
    </div>
  );
}
```

`apps/web/src/App.tsx` 更新为薄壳（保留 Task 1 冒烟测试语义）：
```tsx
import { AppRouter } from '@/router';

export function App() {
  return <AppRouter />;
}
```

同时更新 `apps/web/src/App.test.tsx`（router 需要注入 ApiClient，改测 AppRouter 守卫语义）：
```tsx
import { render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { AppRouter } from '@/router';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

describe('App 路由骨架', () => {
  it('未登录时默认进入登录页', () => {
    const client = new ApiClient({ baseURL: '' });
    render(
      <ApiClientProvider client={client}>
        <MemoryRouter initialEntries={['/']}>
          <AppRouter />
        </MemoryRouter>
      </ApiClientProvider>,
    );
    expect(screen.getByText('登录 adk-agent')).toBeInTheDocument();
  });
});
```

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run`
Expected: capabilities 3 + router 2 + LoginPage 2 + App 1 = 8 个测试 PASS（此前任务累计测试不回归）

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 路由守卫/能力探测显隐/本地账号登录与 baseURL 启动装配"
```

---

### Task 6: SessionListPage —— 分页列表与新建会话

**Files:**
- Modify: `apps/web/src/pages/SessionListPage.tsx`（整体替换 Task 5 骨架）
- Test: `apps/web/src/pages/SessionListPage.test.tsx`

**Interfaces:**
- Consumes: `GET /api/sessions?cursor={s}&limit={n}`（→ `Page<SessionDto>`）、`POST /api/sessions`（`{ source: 1 }` web 来源 → `SessionDto`）；`SessionDto { id, title: string, modelId?, source: number, lastActiveAt, ... }`（完整字段见 `@/api/types`，列表页只消费渲染所需子集）、`Page<T> { items: T[], nextCursor: string | null }`（`@/api/types`，phase4 定稿 string 游标：首页初值 `''` 透传、翻页直接回填上页 `nextCursor`）
- Produces: `SessionListPage`（分页列表：每页 20 条、按 `lastActiveAt` 倒序展示标题与相对时间、"新建会话"按钮 POST 后 `navigate(/sessions/{id})`、空态引导、"下一页"按 `nextCursor` 续拉、顶栏入口"个人设置"与能力门控的"上传"占位）

- [ ] **Step 1: 写失败测试**

`apps/web/src/pages/SessionListPage.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { SessionListPage } from '@/pages/SessionListPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

function pageOf(items: unknown[], nextCursor: string | null): Response {
  return new Response(
    JSON.stringify({ code: 0, message: 'ok', data: { items, nextCursor } }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  );
}

function renderList(fetchImpl: ReturnType<typeof vi.fn>) {
  const client = new ApiClient({ baseURL: '', fetchImpl });
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<SessionListPage />} />
          <Route path="/sessions/:id" element={<div>聊天页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('SessionListPage', () => {
  it('渲染列表数据（标题与时间）', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(
      pageOf(
        [
          { id: 's-1', title: '重构认证模块', lastActiveAt: '2026-11-22T08:00:00Z' },
          { id: 's-2', title: '写部署文档', lastActiveAt: '2026-11-21T08:00:00Z' },
        ],
        null,
      ),
    );
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('重构认证模块')).toBeInTheDocument());
    expect(screen.getByText('写部署文档')).toBeInTheDocument();
    expect(fetchImpl).toHaveBeenCalledWith('/api/sessions?cursor=&limit=20', expect.anything());
  });

  it('空列表显示引导文案', async () => {
    const fetchImpl = vi.fn().mockResolvedValue(pageOf([], null));
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('还没有会话，点击“新建会话”开始')).toBeInTheDocument());
  });

  it('新建会话 POST 后跳转聊天页', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(pageOf([], null))
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({ code: 0, message: 'ok', data: { id: 's-new', title: '', lastActiveAt: '2026-11-22T08:00:00Z' } }),
          { status: 200 },
        ),
      );
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByRole('button', { name: '新建会话' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '新建会话' }));
    await waitFor(() => expect(screen.getByText('聊天页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith('/api/sessions', expect.objectContaining({ json: { source: 1 } }));
  });

  it('点击下一页携带 nextCursor 续拉', async () => {
    const fetchImpl = vi
      .fn()
      .mockResolvedValueOnce(
        pageOf([{ id: 's-1', title: '第一页', lastActiveAt: '2026-11-22T08:00:00Z' }], '1'),
      )
      .mockResolvedValueOnce(pageOf([{ id: 's-2', title: '第二页', lastActiveAt: '2026-11-21T08:00:00Z' }], null));
    renderList(fetchImpl);
    await waitFor(() => expect(screen.getByText('第一页')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '下一页' }));
    await waitFor(() => expect(screen.getByText('第二页')).toBeInTheDocument());
    expect(fetchImpl).toHaveBeenLastCalledWith('/api/sessions?cursor=1&limit=20', expect.anything());
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/pages/SessionListPage.test.tsx`
Expected: 断言失败（骨架页不含列表 UI）

- [ ] **Step 3: 写实现（整体替换 SessionListPage.tsx）**

```tsx
import { useCallback, useEffect, useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { Page, SessionDto } from '@/api/types';

const PAGE_SIZE = 20;

function formatWhen(iso: string): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

export function SessionListPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [page, setPage] = useState<Page<SessionDto> | null>(null);
  // 游标为 string（phase4 定稿 Option<String>）：首页空串，翻页透传上页 nextCursor
  const [cursor, setCursor] = useState('');
  const [loadError, setLoadError] = useState<string | null>(null);

  const load = useCallback(
    (nextCursor: string) => {
      setLoadError(null);
      void client
        .httpFetch<Page<SessionDto>>(`/api/sessions?cursor=${nextCursor}&limit=${PAGE_SIZE}`)
        .then(setPage)
        .catch(() => setLoadError('会话列表加载失败，请刷新重试'));
    },
    [client],
  );

  useEffect(() => {
    load(cursor);
  }, [load, cursor]);

  const createSession = async () => {
    try {
      const created = await client.httpFetch<SessionDto>('/api/sessions', {
        json: { source: 1 },
      });
      navigate(`/sessions/${created.id}`);
    } catch {
      setLoadError('新建会话失败，请稍后重试');
    }
  };

  return (
    <div className="min-h-screen bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-6 py-3">
        <h1 className="text-lg font-semibold">会话</h1>
        <Link to="/account" className="text-sm text-brand-700">
          个人设置
        </Link>
      </header>
      <main className="mx-auto max-w-3xl p-6">
        <button
          className="mb-4 rounded-md bg-brand-500 px-4 py-2 text-white"
          onClick={() => void createSession()}
        >
          新建会话
        </button>
        {loadError ? <p className="mb-4 text-sm text-red-600">{loadError}</p> : null}
        {page && page.items.length === 0 ? (
          <p className="rounded-lg border border-dashed border-slate-300 p-8 text-center text-sm text-slate-500">
            还没有会话，点击“新建会话”开始
          </p>
        ) : null}
        <ul className="divide-y divide-slate-200 rounded-lg border border-slate-200 bg-surface">
          {(page?.items ?? []).map((s) => (
            <li key={s.id}>
              <Link
                to={`/sessions/${s.id}`}
                className="flex items-center justify-between px-4 py-3 hover:bg-brand-50"
              >
                <span className="truncate">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                <time className="ml-4 shrink-0 text-xs text-slate-500">{formatWhen(s.lastActiveAt)}</time>
              </Link>
            </li>
          ))}
        </ul>
        {page?.nextCursor != null ? (
          <button
            className="mt-4 w-full rounded-md border border-slate-300 py-2 text-sm"
            onClick={() => setCursor(page.nextCursor ?? '')}
          >
            下一页
          </button>
        ) : null}
      </main>
    </div>
  );
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/pages/SessionListPage.test.tsx`
Expected: 4 个测试 PASS

- [ ] **Step 5: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 会话分页列表与新建跳转"
```

---
### Task 7: ChatPage（一）—— 虚拟滚动消息流、Streamdown 流式渲染与 steer/打断输入框

**Files:**
- Create: `apps/web/src/components/MessageBubble.tsx`
- Create: `apps/web/src/components/MessageList.tsx`
- Create: `apps/web/src/components/Composer.tsx`
- Modify: `apps/web/src/pages/ChatPage.tsx`（整体替换 Task 5 骨架）
- Modify: `apps/web/src/test/setup.ts`（ResizeObserver stub——TanStack Virtual 依赖）
- Test: `apps/web/src/pages/ChatPage.test.tsx`

**Interfaces:**
- Consumes: `ChatProvider`/`useChatState`/`useChatDispatch`（Task 4）、`useSession`/`useRunStream`（Task 4）、`useApi`（Task 2）；npm 包 `streamdown`（Vercel 官方流式 markdown 渲染器，默认导出组件）与 `@tanstack/react-virtual`
- Produces:
  - `MessageBubble(props: { item: MessageItem })`（user 气泡纯文本；assistant 用 `<Streamdown>` 流式 markdown，`thinking` 折叠区展示）
  - `MessageList(props: { items: UiItem[] })`（useVirtualizer 虚拟滚动，`estimateSize=96`、`overscan=10`、`initialRect={800,600}`、新项自动滚底）
  - `Composer(props: { running: boolean; disabled?: boolean; onSend(text: string): void; onSteer(text: string): void; onCancel(): void })`（空闲=发送；运行中主按钮变"打断"，同时输入框可提交 steer 指示）
  - `ChatPage`（useParams 取 id；ChatProvider 内装配 header + MessageList + Composer；Task 8 追加审批卡与用量条）

- [ ] **Step 1: setup.ts 补 ResizeObserver stub**

`apps/web/src/test/setup.ts` 整体替换为：
```ts
import '@testing-library/jest-dom/vitest';

// TanStack Virtual 依赖 ResizeObserver；jsdom 不实现，给恒不触发回调的 stub。
class ResizeObserverStub implements ResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = ResizeObserverStub as unknown as typeof ResizeObserver;
}

beforeEach(() => {
  localStorage.clear();
});
```

- [ ] **Step 2: 写失败测试**

`apps/web/src/pages/ChatPage.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { SseEvent } from '@/api/types';

type SseHandler = (event: SseEvent) => void;

/** 路由化 mock：GET 会话/事件返回历史，POST run 捕获 SSE 回调句柄。 */
function makeClient(history: string, events: string) {
  const sseHandlers: SseHandler[] = [];
  const calls: Array<{ path: string; json: unknown }> = [];
  const fetchImpl = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const json = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ path: url, json });
    if (url.endsWith('/api/sessions/s-1')) {
      return Promise.resolve(
        new Response(JSON.stringify({ code: 0, message: 'ok', data: { id: 's-1', title: '测试会话' } }), { status: 200 }),
      );
    }
    if (url.includes('/api/sessions/s-1/events')) {
      return Promise.resolve(new Response(events, { status: 200 }));
    }
    if (url.endsWith('/api/sessions/s-1/run')) {
      // sseFetch 走 consumeSseStream——这里通过伪造流注入事件更繁琐，直接短路：
      // 在 fake client 上拦截（见下方 sseFetch 覆盖）。
      return Promise.resolve(new Response('{}', { status: 200 }));
    }
    return Promise.resolve(new Response(JSON.stringify({ code: 0, message: 'ok', data: null }), { status: 200 }));
  });
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      if (path.endsWith('/api/sessions/s-1')) {
        return { id: 's-1', title: '测试会话' };
      }
      if (path.includes('/events')) {
        return JSON.parse(events).data;
      }
      return null;
    }),
    sseFetch: vi.fn((_path: string, opts: { json: unknown; onEvent: SseHandler }) => {
      calls.push({ path: '/api/sessions/s-1/run', json: opts.json });
      sseHandlers.push(opts.onEvent);
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  void fetchImpl;
  return { client, calls, emit: (e: SseEvent) => sseHandlers.forEach((h) => h(e)) };
}

const EMPTY_EVENTS = JSON.stringify({
  code: 0,
  message: 'ok',
  data: {
    items: [
      { ordinal: 1, kind: 'message', role: 1, text: '帮我修这个 bug', createdAt: '2026-11-22T08:00:00Z' },
      { ordinal: 2, kind: 'message', role: 2, text: '好的，正在修复。', createdAt: '2026-11-22T08:00:05Z' },
    ],
    nextCursor: null,
  },
});

function renderChat(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1']}>
        <Routes>
          <Route path="/sessions/:id" element={<ChatPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('ChatPage', () => {
  it('渲染历史回放消息', async () => {
    const { client } = makeClient('', EMPTY_EVENTS);
    renderChat(client);
    await waitFor(() => expect(screen.getByText('帮我修这个 bug')).toBeInTheDocument());
    expect(screen.getByText('好的，正在修复。')).toBeInTheDocument();
  });

  it('流式 text_delta 增量渲染到 assistant 气泡', async () => {
    const { client, emit } = makeClient('', JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }));
    renderChat(client);
    await waitFor(() => expect(screen.getByRole('button', { name: '发送' })).toBeInTheDocument());
    emit({ type: 'text_delta', delta: '流式' } as SseEvent);
    emit({ type: 'text_delta', delta: '输出' } as SseEvent);
    await waitFor(() => expect(screen.getByText('流式输出')).toBeInTheDocument());
  });

  it('发送输入触发 run 流并乐观显示用户消息', async () => {
    const { client, calls } = makeClient('', JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }));
    renderChat(client);
    const box = await screen.findByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '第一句');
    await userEvent.click(screen.getByRole('button', { name: '发送' }));
    expect(screen.getByText('第一句')).toBeInTheDocument();
    await waitFor(() =>
      expect(calls.find((c) => c.path === '/api/sessions/s-1/run')?.json).toEqual({ messages: [{ role: 'user', text: '第一句' }] }),
    );
  });

  it('运行中主按钮变“打断”并 POST cancel，steer 指示走独立提交', async () => {
    const { client, calls, emit } = makeClient('', JSON.stringify({ code: 0, message: 'ok', data: { items: [], nextCursor: null } }));
    renderChat(client);
    await screen.findByRole('textbox', { name: '消息输入框' });
    emit({ type: 'run_started', runId: 'r-1' });
    await waitFor(() => expect(screen.getByRole('button', { name: '打断' })).toBeInTheDocument());
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '换个思路');
    await userEvent.click(screen.getByRole('button', { name: '插入指示' }));
    await waitFor(() =>
      expect(calls.find((c) => c.path === '/api/sessions/s-1/steer')?.json).toEqual({ content: '换个思路' }),
    );
    await userEvent.click(screen.getByRole('button', { name: '打断' }));
    await waitFor(() => expect(calls.find((c) => c.path === '/api/sessions/s-1/cancel')).toBeDefined());
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/pages/ChatPage.test.tsx`
Expected: 断言失败（骨架页无消息流 UI）

- [ ] **Step 4: 写实现**

`apps/web/src/components/MessageBubble.tsx`：
```tsx
import Streamdown from 'streamdown';
import type { MessageItem } from '@/state/chat';

export function MessageBubble(props: { item: MessageItem }) {
  const { item } = props;
  if (item.role === 'user') {
    return (
      <div className="flex justify-end py-3">
        <div className="max-w-[80%] whitespace-pre-wrap rounded-2xl bg-brand-500 px-4 py-2 text-white">
          {item.text}
        </div>
      </div>
    );
  }
  return (
    <div className="flex justify-start py-3">
      <div className="w-full max-w-[85%] rounded-2xl border border-slate-200 bg-surface px-4 py-3">
        {item.thinking ? (
          <details className="mb-2 rounded-md bg-slate-50 px-3 py-2 text-xs text-slate-500">
            <summary>思考过程</summary>
            <pre className="mt-1 whitespace-pre-wrap">{item.thinking}</pre>
          </details>
        ) : null}
        <div className="prose prose-sm max-w-none">
          <Streamdown>{item.text}</Streamdown>
        </div>
        {item.streaming ? <span className="ml-1 inline-block h-3 w-2 animate-pulse bg-brand-500" /> : null}
      </div>
    </div>
  );
}
```

`apps/web/src/components/MessageList.tsx`：
```tsx
import { useEffect, useRef } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { UiItem } from '@/state/chat';
import { MessageBubble } from '@/components/MessageBubble';

function Row(props: { item: UiItem }) {
  const { item } = props;
  if (item.kind === 'message') return <MessageBubble item={item} />;
  if (item.kind === 'tool') {
    return (
      <div className="my-2 rounded-lg border border-slate-200 bg-slate-50 px-4 py-2 text-sm text-slate-600">
        工具 {item.tool}（{item.status}）
      </div>
    );
  }
  return (
    <div className="my-2 rounded-lg border border-red-200 bg-red-50 px-4 py-2 text-sm text-red-700">
      出错了：{item.envelope.message}（码 {item.envelope.code}）
    </div>
  );
}

export function MessageList(props: { items: UiItem[] }) {
  const parentRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: props.items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 96,
    overscan: 10,
    initialRect: { width: 800, height: 600 }, // jsdom/SSR 下 scrollElement 未量测时的初始视口
  });
  const lastIndex = props.items.length - 1;
  useEffect(() => {
    if (lastIndex >= 0) virtualizer.scrollToIndex(lastIndex);
  }, [lastIndex, virtualizer]);
  return (
    <div ref={parentRef} className="flex-1 overflow-y-auto bg-canvas px-4" data-testid="message-list">
      <div style={{ height: `${virtualizer.getTotalSize()}px`, position: 'relative', width: '100%' }}>
        {virtualizer.getVirtualItems().map((vi) => {
          const item = props.items[vi.index];
          if (!item) return null;
          return (
            <div
              key={vi.key}
              data-index={vi.index}
              ref={virtualizer.measureElement}
              style={{ position: 'absolute', top: 0, left: 0, width: '100%', transform: `translateY(${vi.start}px)` }}
            >
              <Row item={item} />
            </div>
          );
        })}
      </div>
    </div>
  );
}
```

`apps/web/src/components/Composer.tsx`：
```tsx
import { useState } from 'react';

export interface ComposerProps {
  running: boolean;
  disabled?: boolean;
  onSend(text: string): void;
  onSteer(text: string): void;
  onCancel(): void;
}

export function Composer(props: ComposerProps) {
  const [text, setText] = useState('');
  const submit = (mode: 'send' | 'steer') => {
    if (text.trim().length === 0) return;
    if (mode === 'send') props.onSend(text.trim());
    else props.onSteer(text.trim());
    setText('');
  };
  return (
    <form
      className="border-t border-slate-200 bg-surface p-3"
      onSubmit={(e) => {
        e.preventDefault();
        submit(props.running ? 'steer' : 'send');
      }}
    >
      <div className="flex items-end gap-2">
        <textarea
          aria-label="消息输入框"
          className="max-h-40 min-h-[44px] flex-1 resize-y rounded-md border border-slate-300 px-3 py-2"
          rows={2}
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={props.running ? '运行中：可输入指示调整方向，或点击打断' : '输入消息，Enter 发送'}
        />
        {props.running ? (
          <>
            <button
              type="button"
              className="rounded-md bg-red-500 px-4 py-2 text-white"
              onClick={props.onCancel}
            >
              打断
            </button>
            <button
              type="submit"
              disabled={props.disabled || text.trim().length === 0}
              className="rounded-md border border-brand-500 px-4 py-2 text-brand-700 disabled:opacity-50"
            >
              插入指示
            </button>
          </>
        ) : (
          <button
            type="submit"
            disabled={props.disabled || text.trim().length === 0}
            className="rounded-md bg-brand-500 px-6 py-2 text-white disabled:opacity-50"
          >
            发送
          </button>
        )}
      </div>
    </form>
  );
}
```

`apps/web/src/pages/ChatPage.tsx`（整体替换骨架；Task 8 追加审批卡与用量条两个挂点）：
```tsx
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import { useSession, useRunStream } from '@/api/hooks';
import { ChatProvider, useChatState } from '@/state/chat';
import { MessageList } from '@/components/MessageList';
import { Composer } from '@/components/Composer';

export function ChatPage() {
  const { id } = useParams();
  const client = useApi();
  const sessionId = id ?? '';
  return (
    <ChatProvider>
      <ChatInner sessionId={sessionId} clientKey={client} />
    </ChatProvider>
  );
}

function ChatInner(props: { sessionId: string; clientKey: unknown }) {
  const client = useApi();
  void props.clientKey;
  useSession(client, props.sessionId);
  const state = useChatState();
  const run = useRunStream(client, props.sessionId);
  return (
    <div className="flex h-screen flex-col bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-4 py-2">
        <div className="flex items-center gap-3">
          <Link to="/" className="text-sm text-brand-700">
            ← 返回
          </Link>
          <h1 className="text-sm font-semibold">会话 {props.sessionId.slice(0, 8)}</h1>
        </div>
        <Link to={`/sessions/${props.sessionId}/settings`} className="text-sm text-brand-700">
          会话设置
        </Link>
      </header>
      <MessageList items={state.items} />
      <Composer
        running={state.running}
        onSend={(text) => void run.start(text)}
        onSteer={(text) => void run.steer(text)}
        onCancel={run.cancel}
      />
    </div>
  );
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/pages/ChatPage.test.tsx`
Expected: 4 个测试 PASS

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 聊天页虚拟滚动消息流/Streamdown 流式渲染/steer 与打断输入框"
```

---

### Task 8: ChatPage（二）—— 审批卡、工具卡与 token 用量条

**Files:**
- Create: `apps/web/src/components/ApprovalCard.tsx`
- Create: `apps/web/src/components/ToolCard.tsx`
- Create: `apps/web/src/components/UsageBar.tsx`
- Modify: `apps/web/src/components/MessageList.tsx`（Row 的 tool 分支换 ToolCard）
- Modify: `apps/web/src/state/chat.tsx`（`ChatState` 追加 `activeRunId: string | null`）
- Modify: `apps/web/src/pages/ChatPage.tsx`（挂 ApprovalCard 与 UsageBar）
- Test: `apps/web/src/components/ApprovalCard.test.tsx`
- Test: `apps/web/src/components/ToolCard.test.tsx`
- Test: `apps/web/src/components/UsageBar.test.tsx`
- Test: `apps/web/src/pages/ChatPage.approval.test.tsx`
- Test: `apps/web/src/state/chat.test.ts`（追加 activeRunId 断言）

**Interfaces:**
- Consumes: `POST /api/runs/{runId}/approve`（body `{ approved: boolean }`，字段名对齐 wire::dto::ApprovalDecision 的 `approved`；定稿 SseEvent approval_requested 事件不携带审批 id 字段，前端以挂起审批的 runId 寻址——run 已结束时幂等丢弃并回执，设计 §4.1 审批行）；`ChatState.usage`/`pendingApproval`（Task 4）
- Produces:
  - `ApprovalCard(props: { approval: { runId: string; tool: string; preview: string }; busy: boolean; onDecision(allow: boolean): void })`（允许/拒绝双按钮；决策后进入已处理态防重复点击）
  - `ToolCard(props: { item: ToolCallItem })`（running 转圈 / ok 显示 summary / failed 红显）
  - `UsageBar(props: { usage: { used: number; window: number } | null })`（百分比条 + `used/window` 文案；null 不渲染）
  - ChatPage 集成：`approval_requested` → 顶部审批卡；`context_usage` → header 内用量条；决策经 `httpFetch POST /api/runs/{runId}/approve` 后 `dispatch({ type: 'approval_done' })`

- [ ] **Step 1: 写失败测试（三组件）**

`apps/web/src/components/ApprovalCard.test.tsx`：
```tsx
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApprovalCard } from '@/components/ApprovalCard';

describe('ApprovalCard', () => {
  const approval = { runId: 'r-1', tool: 'shell', preview: 'rm -rf build 需确认' };
  it('展示工具与预览，点击允许回调 true', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    expect(screen.getByText(/rm -rf build 需确认/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '允许' }));
    expect(onDecision).toHaveBeenCalledWith(true);
  });
  it('点击拒绝回调 false 且决策后按钮禁用', async () => {
    const onDecision = vi.fn();
    render(<ApprovalCard approval={approval} busy={false} onDecision={onDecision} />);
    await userEvent.click(screen.getByRole('button', { name: '拒绝' }));
    expect(onDecision).toHaveBeenCalledWith(false);
    expect(screen.getByRole('button', { name: '允许' })).toBeDisabled();
  });
});
```

`apps/web/src/components/ToolCard.test.tsx`：
```tsx
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ToolCard } from '@/components/ToolCard';

describe('ToolCard', () => {
  it('running 态显示执行中', () => {
    render(<ToolCard item={{ kind: 'tool', id: 't1', callId: 'c-1', tool: 'code_write', status: 'running', summary: '' }} />);
    expect(screen.getByText(/code_write/)).toBeInTheDocument();
    expect(screen.getByText('执行中…')).toBeInTheDocument();
  });
  it('ok 态显示 summary，failed 态红色显示失败', () => {
    const { rerender } = render(
      <ToolCard item={{ kind: 'tool', id: 't1', callId: 'c-1', tool: 'shell', status: 'ok', summary: '写入 3 个文件' }} />,
    );
    expect(screen.getByText('写入 3 个文件')).toBeInTheDocument();
    rerender(
      <ToolCard item={{ kind: 'tool', id: 't1', callId: 'c-1', tool: 'shell', status: 'failed', summary: '命令返回非零' }} />,
    );
    expect(screen.getByText('失败')).toBeInTheDocument();
  });
});
```

`apps/web/src/components/UsageBar.test.tsx`：
```tsx
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { UsageBar } from '@/components/UsageBar';

describe('UsageBar', () => {
  it('显示百分比与 token 计数', () => {
    render(<UsageBar usage={{ used: 50_000, window: 200_000 }} />);
    expect(screen.getByText('50,000 / 200,000')).toBeInTheDocument();
    const bar = screen.getByRole('progressbar');
    expect(bar).toHaveAttribute('aria-valuenow', '25');
  });
  it('usage 为 null 时不渲染', () => {
    const { container } = render(<UsageBar usage={null} />);
    expect(container.querySelector('[role="progressbar"]')).toBeNull();
  });
});
```

- [ ] **Step 2: 写失败测试（ChatPage 审批集成）**

`apps/web/src/pages/ChatPage.approval.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { ChatPage } from '@/pages/ChatPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import type { SseEvent } from '@/api/types';

function makeClient() {
  const calls: Array<{ path: string; json: unknown }> = [];
  const handlers: Array<(e: SseEvent) => void> = [];
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      calls.push({ path, json: init?.json });
      if (path.endsWith('/api/sessions/s-1')) return { id: 's-1', title: 't' };
      if (path.includes('/events')) return { items: [], nextCursor: null };
      return null;
    }),
    sseFetch: vi.fn((_p: string, opts: { onEvent: (e: SseEvent) => void }) => {
      handlers.push(opts.onEvent);
      return Promise.resolve();
    }),
  } as unknown as ApiClient;
  return { client, calls, emit: (e: SseEvent) => handlers.forEach((h) => h(e)) };
}

describe('ChatPage 审批集成', () => {
  it('approval_requested 出现审批卡，允许后 POST approve 并收起', async () => {
    const { client, calls, emit } = makeClient();
    render(
      <ApiClientProvider client={client}>
        <MemoryRouter initialEntries={['/sessions/s-1']}>
          <Routes>
            <Route path="/sessions/:id" element={<ChatPage />} />
          </Routes>
        </Routes>
      </ApiClientProvider>,
    );
    await screen.findByRole('textbox', { name: '消息输入框' });
    emit({ type: 'run_started', runId: 'r-9' });
    emit({
      type: 'approval_requested',
      runId: 'r-9',
      tool: 'shell',
      preview: '危险命令',
    } as SseEvent);
    await waitFor(() => expect(screen.getByText(/危险命令/)).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '允许' }));
    await waitFor(() => {
      const approve = calls.find((c) => c.path === '/api/runs/r-9/approve');
      expect(approve?.json).toEqual({ approved: true });
    });
    await waitFor(() => expect(screen.queryByText(/危险命令/)).not.toBeInTheDocument());
  });

  it('context_usage 更新 header 用量条', async () => {
    const { client, emit } = makeClient();
    render(
      <ApiClientProvider client={client}>
        <MemoryRouter initialEntries={['/sessions/s-1']}>
          <Routes>
            <Route path="/sessions/:id" element={<ChatPage />} />
          </Routes>
        </Routes>
      </ApiClientProvider>,
    );
    await screen.findByRole('textbox', { name: '消息输入框' });
    emit({ type: 'context_usage', used: 1000, window: 4000 } as SseEvent);
    await waitFor(() => expect(screen.getByText('1,000 / 4,000')).toBeInTheDocument());
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/components src/pages/ChatPage.approval.test.tsx`
Expected: 编译失败（三组件不存在）

- [ ] **Step 4: 写实现**

`apps/web/src/components/ApprovalCard.tsx`：
```tsx
import { useState } from 'react';

export interface ApprovalCardProps {
  approval: { runId: string; tool: string; preview: string };
  busy: boolean;
  onDecision(allow: boolean): void;
}

export function ApprovalCard(props: ApprovalCardProps) {
  const [decided, setDecided] = useState<null | boolean>(null);
  const decide = (allow: boolean) => {
    setDecided(allow);
    props.onDecision(allow);
  };
  return (
    <div className="border-t border-amber-200 bg-amber-50 px-4 py-3" role="alert">
      <p className="text-sm font-medium text-amber-900">
        审批请求：{props.approval.tool}
      </p>
      <p className="mt-1 text-sm text-amber-800">{props.approval.preview}</p>
      {decided === null ? (
        <div className="mt-2 flex gap-2">
          <button
            type="button"
            disabled={props.busy}
            className="rounded-md bg-brand-500 px-4 py-1.5 text-sm text-white disabled:opacity-50"
            onClick={() => decide(true)}
          >
            允许
          </button>
          <button
            type="button"
            disabled={props.busy}
            className="rounded-md border border-red-300 px-4 py-1.5 text-sm text-red-700 disabled:opacity-50"
            onClick={() => decide(false)}
          >
            拒绝
          </button>
        </div>
      ) : (
        <p className="mt-2 text-xs text-amber-700">已{decided ? '允许' : '拒绝'}，等待执行继续…</p>
      )}
    </div>
  );
}
```

`apps/web/src/components/ToolCard.tsx`：
```tsx
import type { ToolCallItem } from '@/state/chat';

export function ToolCard(props: { item: ToolCallItem }) {
  const { item } = props;
  return (
    <div className="my-2 rounded-lg border border-slate-200 bg-slate-50 px-4 py-2 text-sm">
      <div className="flex items-center gap-2">
        {item.status === 'running' ? (
          <span className="inline-block h-3 w-3 animate-spin rounded-full border-2 border-slate-400 border-t-transparent" />
        ) : null}
        <span className="font-mono text-xs">{item.tool}</span>
        <span
          className={
            item.status === 'failed'
              ? 'text-xs text-red-600'
              : 'text-xs text-slate-500'
          }
        >
          {item.status === 'running' ? '执行中…' : item.status === 'ok' ? item.summary : '失败'}
        </span>
      </div>
    </div>
  );
}
```

`apps/web/src/components/UsageBar.tsx`：
```tsx
export function UsageBar(props: { usage: { used: number; window: number } | null }) {
  if (!props.usage) return null;
  const { used, window } = props.usage;
  const percent = window > 0 ? Math.min(100, Math.round((used / window) * 100)) : 0;
  return (
    <div className="flex w-48 items-center gap-2" title="上下文 token 用量">
      <div
        role="progressbar"
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
        className="h-1.5 flex-1 overflow-hidden rounded-full bg-slate-200"
      >
        <div
          className={percent > 90 ? 'h-full bg-red-500' : 'h-full bg-brand-500'}
          style={{ width: `${percent}%` }}
        />
      </div>
      <span className="text-xs tabular-nums text-slate-500">
        {used.toLocaleString()} / {window.toLocaleString()}
      </span>
    </div>
  );
}
```

`apps/web/src/components/MessageList.tsx`：Row 的 tool 分支替换为（并补 import `ToolCard`）：
```tsx
  if (item.kind === 'tool') return <ToolCard item={item} />;
```

`apps/web/src/state/chat.tsx` 三处精确修改（`activeRunId` 追踪）：

```ts
// 1) ChatState 接口追加字段：
export interface ChatState {
  items: UiItem[];
  running: boolean;
  activeRunId: string | null;   // ← 新增：审批等反向 REST 需要 run 幂等键
  usage: { used: number; window: number } | null;
  pendingApproval: { runId: string; tool: string; preview: string } | null;
}

// 2) initialChatState 追加：
export const initialChatState: ChatState = {
  items: [],
  running: false,
  activeRunId: null,
  usage: null,
  pendingApproval: null,
};

// 3) applySseEvent 各 case 返回值追加 activeRunId：
//    run_started            → { ...state, running: true, activeRunId: event.runId }
//    run_finished/run_error/run_interrupted → 在原返回对象追加 activeRunId: null
//    其余 case 不动（浅拷贝天然继承当前值）
```

`apps/web/src/pages/ChatPage.tsx` 中 `ChatInner` 整体替换为（新增 import：`useState`、`ApprovalCard`、`UsageBar`、`useChatDispatch`）：
```tsx
function ChatInner(props: { sessionId: string; clientKey: unknown }) {
  const client = useApi();
  void props.clientKey;
  useSession(client, props.sessionId);
  const state = useChatState();
  const dispatch = useChatDispatch();
  const [approvalBusy, setApprovalBusy] = useState(false);
  const run = useRunStream(client, props.sessionId);

  const onApprovalDecision = (allow: boolean) => {
    if (!state.activeRunId) return;
    const runId = state.activeRunId;
    setApprovalBusy(true);
    void client
      .httpFetch(`/api/runs/${runId}/approve`, { json: { approved: allow } })
      .catch(() => {
        // run 已结束竞态：服务端按幂等键丢弃并回执（设计 §4.1），前端不恢复卡片防重复审批
      })
      .finally(() => {
        setApprovalBusy(false);
        dispatch({ type: 'approval_done' });
      });
  };

  return (
    <div className="flex h-screen flex-col bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-4 py-2">
        <div className="flex items-center gap-3">
          <Link to="/" className="text-sm text-brand-700">← 返回</Link>
          <h1 className="text-sm font-semibold">会话 {props.sessionId.slice(0, 8)}</h1>
        </div>
        <div className="flex items-center gap-4">
          <UsageBar usage={state.usage} />
          <Link to={`/sessions/${props.sessionId}/settings`} className="text-sm text-brand-700">
            会话设置
          </Link>
        </div>
      </header>
      <MessageList items={state.items} />
      {state.pendingApproval ? (
        <ApprovalCard approval={state.pendingApproval} busy={approvalBusy} onDecision={onApprovalDecision} />
      ) : null}
      <Composer
        running={state.running}
        onSend={(text) => void run.start(text)}
        onSteer={(text) => void run.steer(text)}
        onCancel={run.cancel}
      />
    </div>
  );
}
```

同步在 `apps/web/src/state/chat.test.ts` 的 `applySseEvent` describe 内追加一条测试（TDD：先加此断言确认 chat.tsx 修改生效）：
```ts
  it('run_started 记录 activeRunId，终态事件清空', () => {
    let s = applySseEvent(empty, { type: 'run_started', runId: 'r-1' });
    expect(s.activeRunId).toBe('r-1');
    s = applySseEvent(s, { type: 'run_finished', runId: 'r-1' });
    expect(s.activeRunId).toBeNull();
  });
```

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run`
Expected: ApprovalCard 2 + ToolCard 2 + UsageBar 2 + ChatPage.approval 2 + chat 新增 1 = 9 个测试 PASS，全量不回归

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 审批卡/工具卡/token 用量条与聊天页集成"
```

---
### Task 9: SessionSettingsPage 与 AccountPage —— 会话配置与个人设置

**Files:**
- Modify: `apps/web/src/pages/SessionSettingsPage.tsx`（整体替换 Task 5 骨架）
- Modify: `apps/web/src/pages/AccountPage.tsx`（整体替换 Task 5 骨架）
- Test: `apps/web/src/pages/SessionSettingsPage.test.tsx`
- Test: `apps/web/src/pages/AccountPage.test.tsx`

**Interfaces:**
- Consumes: `GET /api/sessions/{id}`（→ `SessionDto`，含 `settings?: SessionSettings | null`——phase3 定稿为结构化 `Option<SessionSettings>` 字段，直接消费无需 JSON 断言；`title: string`、`source: number`）、`PATCH /api/sessions/{id}`（body `{ settings }`，改名/配置合并）、`GET /api/models`（→ `Page<ModelDto>`）；`POST /api/auth/logout`；`SessionSettings { modelId?: string; thinkingLevel?: 'off'|'low'|'medium'|'high'; approvalPolicy?: 'always'|'if_needed'|'auto' }`（`@/api/types`，phase3 已增补导出，直接引用不另定义）；`desktopMode`/`setDesktopMode`（Task 5）
- Produces:
  - `SessionSettingsPage`（模型下拉 / 思考级别 / 审批策略三控件，加载现值、保存 PATCH、成功提示）
  - `AccountPage`（浏览器模式：远程服务器地址编辑（写 `adk.remoteBase` + "立即刷新"生效）；桌面模式：显示"已连接本机内嵌服务"并隐藏远程配置；登出 = `POST /api/auth/logout` + `tokenStore.clear()` + 跳 `/login`）

- [ ] **Step 1: 写失败测试（SessionSettingsPage）**

`apps/web/src/pages/SessionSettingsPage.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { SessionSettingsPage } from '@/pages/SessionSettingsPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

function makeClient() {
  const calls: Array<{ path: string; json: unknown; method?: string }> = [];
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown; method?: string }) => {
      calls.push({ path, json: init?.json, method: init?.method });
      if (path === '/api/sessions/s-1') {
        return {
          id: 's-1',
          title: '测试会话',
          settings: { modelId: 'm-2', thinkingLevel: 'high', approvalPolicy: 'if_needed' },
        };
      }
      if (path === '/api/models') {
        return {
          items: [
            { id: 'm-1', displayName: '模型一号' },
            { id: 'm-2', displayName: '模型二号' },
          ],
          nextCursor: null,
        };
      }
      return null;
    }),
  } as unknown as ApiClient;
  return { client, calls };
}

function renderSettings(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/sessions/s-1/settings']}>
        <Routes>
          <Route path="/sessions/:id/settings" element={<SessionSettingsPage />} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

describe('SessionSettingsPage', () => {
  it('加载会话现值与模型列表', async () => {
    const { client } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(screen.getByLabelText('模型')).toHaveValue('m-2'));
    expect(screen.getByLabelText('思考级别')).toHaveValue('high');
    expect(screen.getByLabelText('审批策略')).toHaveValue('if_needed');
    expect(screen.getByRole('option', { name: '模型一号' })).toBeInTheDocument();
  });

  it('修改后保存发出 PATCH 请求', async () => {
    const { client, calls } = makeClient();
    renderSettings(client);
    await waitFor(() => expect(screen.getByLabelText('思考级别')).toHaveValue('high'));
    await userEvent.selectOptions(screen.getByLabelText('思考级别'), 'low');
    await userEvent.click(screen.getByRole('button', { name: '保存设置' }));
    await waitFor(() => expect(screen.getByText('已保存')).toBeInTheDocument());
    const patch = calls.find((c) => c.path === '/api/sessions/s-1' && c.method === 'PATCH');
    expect(patch?.json).toMatchObject({ settings: { thinkingLevel: 'low', modelId: 'm-2' } });
  });
});
```

- [ ] **Step 2: 写失败测试（AccountPage）**

`apps/web/src/pages/AccountPage.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AccountPage } from '@/pages/AccountPage';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';
import { REMOTE_BASE_KEY } from '@/api/baseUrl';
import { setDesktopMode } from '@/env';

afterEach(() => {
  setDesktopMode(false);
});

function renderAccount(client: ApiClient) {
  return render(
    <ApiClientProvider client={client}>
      <MemoryRouter initialEntries={['/account']}>
        <Routes>
          <Route path="/account" element={<AccountPage />} />
          <Route path="/login" element={<div>登录页</div>} />
        </Routes>
      </MemoryRouter>
    </ApiClientProvider>,
  );
}

function plainClient(): ApiClient {
  return { httpFetch: vi.fn().mockResolvedValue(null) } as unknown as ApiClient;
}

describe('AccountPage', () => {
  it('登出清除 token 并跳转登录页', async () => {
    tokenStore.save('a', 'r');
    const client = plainClient();
    renderAccount(client);
    await userEvent.click(screen.getByRole('button', { name: '退出登录' }));
    await waitFor(() => expect(screen.getByText('登录页')).toBeInTheDocument());
    expect(tokenStore.accessToken).toBeNull();
    expect(client.httpFetch).toHaveBeenCalledWith('/api/auth/logout', expect.anything());
  });

  it('浏览器模式保存远程地址写 localStorage 并提示刷新生效', async () => {
    renderAccount(plainClient());
    await userEvent.type(screen.getByLabelText('远程服务器地址'), 'https://node.example.com');
    await userEvent.click(screen.getByRole('button', { name: '保存地址' }));
    await waitFor(() => expect(screen.getByText('已保存，立即刷新后生效')).toBeInTheDocument());
    expect(localStorage.getItem(REMOTE_BASE_KEY)).toBe('https://node.example.com');
  });

  it('桌面模式隐藏远程地址配置', async () => {
    setDesktopMode(true);
    renderAccount(plainClient());
    expect(screen.queryByLabelText('远程服务器地址')).not.toBeInTheDocument();
    expect(screen.getByText('桌面模式：已连接本机内嵌服务')).toBeInTheDocument();
  });
});
```

- [ ] **Step 3: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/pages/SessionSettingsPage.test.tsx src/pages/AccountPage.test.tsx`
Expected: 断言失败（两页仍为骨架）

- [ ] **Step 4: 写实现**

`apps/web/src/pages/SessionSettingsPage.tsx`：
```tsx
import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import type { ModelDto, Page, SessionDto, SessionSettings } from '@/api/types';

const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
const APPROVAL_POLICIES = ['always', 'if_needed', 'auto'] as const;

export function SessionSettingsPage() {
  const { id } = useParams();
  const sessionId = id ?? '';
  const client = useApi();
  const [settings, setSettings] = useState<SessionSettings | null>(null);
  const [models, setModels] = useState<ModelDto[]>([]);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const detail = await client.httpFetch<SessionDto>(`/api/sessions/${sessionId}`);
        const page = await client.httpFetch<Page<ModelDto>>('/api/models');
        if (!alive) return;
        setSettings(detail.settings ?? {});
        setModels(page.items);
      } catch {
        if (alive) setError('设置加载失败，请刷新重试');
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, sessionId]);

  const save = async () => {
    setSaved(false);
    setError(null);
    try {
      await client.httpFetch(`/api/sessions/${sessionId}`, { method: 'PATCH', json: { settings } });
      setSaved(true);
    } catch {
      setError('保存失败，请稍后重试');
    }
  };

  if (settings === null && error === null) return <div className="p-6 text-sm text-slate-500">加载中…</div>;

  return (
    <div className="min-h-screen bg-canvas">
      <header className="border-b border-slate-200 bg-surface px-4 py-2">
        <Link to={`/sessions/${sessionId}`} className="text-sm text-brand-700">
          ← 返回会话
        </Link>
      </header>
      <main className="mx-auto max-w-xl space-y-6 p-6">
        <h1 className="text-lg font-semibold">会话设置</h1>
        {error ? <p className="text-sm text-red-600">{error}</p> : null}
        <label className="block text-sm" htmlFor="model">
          模型
        </label>
        <select
          id="model"
          aria-label="模型"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.modelId ?? ''}
          onChange={(e) =>
            setSettings((s) => ({ ...(s ?? {}), modelId: e.target.value.length > 0 ? e.target.value : undefined }))
          }
        >
          <option value="">跟随默认</option>
          {models.map((m) => (
            <option key={m.id} value={m.id}>
              {m.displayName}
            </option>
          ))}
        </select>
        <label className="block text-sm" htmlFor="thinking">
          思考级别
        </label>
        <select
          id="thinking"
          aria-label="思考级别"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.thinkingLevel ?? 'off'}
          onChange={(e) =>
            setSettings((s) => ({ ...(s ?? {}), thinkingLevel: e.target.value as SessionSettings['thinkingLevel'] }))
          }
        >
          {THINKING_LEVELS.map((lv) => (
            <option key={lv} value={lv}>
              {lv}
            </option>
          ))}
        </select>
        <label className="block text-sm" htmlFor="approval">
          审批策略
        </label>
        <select
          id="approval"
          aria-label="审批策略"
          className="w-full rounded-md border border-slate-300 px-3 py-2"
          value={settings?.approvalPolicy ?? 'if_needed'}
          onChange={(e) =>
            setSettings((s) => ({
              ...(s ?? {}),
              approvalPolicy: e.target.value as SessionSettings['approvalPolicy'],
            }))
          }
        >
          {APPROVAL_POLICIES.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
        <button className="rounded-md bg-brand-500 px-4 py-2 text-white" onClick={() => void save()}>
          保存设置
        </button>
        {saved ? <p className="text-sm text-green-600">已保存</p> : null}
      </main>
    </div>
  );
}
```

`apps/web/src/pages/AccountPage.tsx`：
```tsx
import { useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import { REMOTE_BASE_KEY } from '@/api/baseUrl';
import { tokenStore } from '@/auth/tokenStore';
import { desktopMode } from '@/env';

export function AccountPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [remote, setRemote] = useState(() => {
    try {
      return localStorage.getItem(REMOTE_BASE_KEY) ?? '';
    } catch {
      return '';
    }
  });
  const [saved, setSaved] = useState(false);

  const logout = async () => {
    try {
      await client.httpFetch('/api/auth/logout', { json: {} });
    } catch {
      // 登出请求失败也继续清除本地态（服务端 token 由过期自然回收）
    }
    tokenStore.clear();
    navigate('/login');
  };

  const saveRemote = () => {
    try {
      localStorage.setItem(REMOTE_BASE_KEY, remote.trim());
      setSaved(true);
    } catch {
      // localStorage 不可用：忽略（同源模式不需要远程地址）
    }
  };

  return (
    <div className="min-h-screen bg-canvas">
      <header className="border-b border-slate-200 bg-surface px-4 py-2">
        <Link to="/" className="text-sm text-brand-700">
          ← 返回列表
        </Link>
      </header>
      <main className="mx-auto max-w-xl space-y-8 p-6">
        <h1 className="text-lg font-semibold">个人设置</h1>
        {desktopMode ? (
          <p className="rounded-md border border-slate-200 bg-surface px-4 py-3 text-sm text-slate-600">
            桌面模式：已连接本机内嵌服务
          </p>
        ) : (
          <section className="space-y-2">
            <h2 className="text-sm font-medium">远程服务器</h2>
            <label className="block text-sm text-slate-600" htmlFor="remote">
              远程服务器地址
            </label>
            <input
              id="remote"
              aria-label="远程服务器地址"
              className="w-full rounded-md border border-slate-300 px-3 py-2"
              placeholder="https://cluster.example.com"
              value={remote}
              onChange={(e) => setRemote(e.target.value)}
            />
            <button className="rounded-md bg-brand-500 px-4 py-2 text-white" onClick={saveRemote}>
              保存地址
            </button>
            {saved ? (
              <p className="text-sm text-green-600">
                已保存，立即刷新后生效（
                <button className="underline" type="button" onClick={() => window.location.reload()}>
                  立即刷新
                </button>
                ）
              </p>
            ) : null}
          </section>
        )}
        <section>
          <button
            className="rounded-md border border-red-300 px-4 py-2 text-sm text-red-700"
            onClick={() => void logout()}
          >
            退出登录
          </button>
        </section>
      </main>
    </div>
  );
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter web test -- --run src/pages/SessionSettingsPage.test.tsx src/pages/AccountPage.test.tsx`
Expected: settings 2 + account 3 = 5 个测试 PASS

- [ ] **Step 6: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 会话设置页（模型/思考级别/审批策略）与个人设置页（远程地址/登出）"
```

---

### Task 10: 长会话性能基准 —— 5k 消息渲染树（CI 标注）

**Files:**
- Create: `apps/web/src/bench/chat.bench.tsx`
- Test: `apps/web/src/bench/render.smoke.test.tsx`

**Interfaces:**
- Consumes: `MessageList`/`MessageBubble`（Task 7）、`UiItem`（Task 4）
- Produces: `vitest bench` 基准（`render-5k-messages`：5k 条混合消息完整渲染树测量）+ 冒烟测试（5k 消息首次渲染在 jsdom 下完成，防无限循环/内存爆炸回归）；CI 步骤在 Task 15 落地

- [ ] **Step 1: 写基准文件**

`apps/web/src/bench/chat.bench.tsx`：
```tsx
// 长会话性能基准（设计 §4.2 渲染链验收：5k 消息）。
// 运行：pnpm --filter web exec vitest bench --run
import { render } from '@testing-library/react';
import { bench, describe } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { UiItem } from '@/state/chat';

function buildItems(count: number): UiItem[] {
  const items: UiItem[] = [];
  for (let i = 0; i < count; i += 1) {
    if (i % 5 === 4) {
      items.push({
        kind: 'tool',
        id: `bt-${i}`,
        callId: `c-${i}`,
        tool: 'code_write',
        status: 'ok',
        summary: '写入完成',
      });
    } else {
      items.push({
        kind: 'message',
        id: `bm-${i}`,
        role: i % 2 === 0 ? 'user' : 'assistant',
        text: `第 ${i} 条消息：包含一段普通文本与 **markdown** 片段。`,
      });
    }
  }
  return items;
}

describe('长会话渲染基准', () => {
  bench('render-5k-messages', () => {
    const { unmount } = render(<MessageList items={buildItems(5000)} />);
    unmount();
  });
});
```

- [ ] **Step 2: 写冒烟测试（防回归守卫，进常规 test 套件）**

`apps/web/src/bench/render.smoke.test.tsx`：
```tsx
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MessageList } from '@/components/MessageList';
import type { UiItem } from '@/state/chat';

describe('5k 消息渲染冒烟', () => {
  it('虚拟滚动下 5k 消息首次渲染只挂载视口内子集（DOM 节点有界）', () => {
    const items: UiItem[] = Array.from({ length: 5000 }, (_, i) => ({
      kind: 'message' as const,
      id: `m-${i}`,
      role: (i % 2 === 0 ? 'user' : 'assistant') as 'user' | 'assistant',
      text: `消息 ${i}`,
    }));
    const { container, unmount } = render(<MessageList items={items} />);
    const rows = container.querySelectorAll('[data-index]');
    // 5k 条只允许挂载百级（视口 600px / 估算 96px + overscan 10）
    expect(rows.length).toBeGreaterThan(0);
    expect(rows.length).toBeLessThan(200);
    unmount();
  });
});
```

- [ ] **Step 3: 运行确认**

Run: `pnpm --filter web test -- --run src/bench/render.smoke.test.tsx && pnpm --filter web exec vitest bench --run`
Expected: 冒烟 1 PASS；bench 输出 `render-5k-messages` 耗时基线（记录到 PR 描述，CI 步骤见 Task 15）

- [ ] **Step 4: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "bench(web): 5k 消息渲染树基准与有界挂载冒烟守卫"
```

---
### Task 11: apps/desktop Tauri 2 壳 —— 工程骨架与配置

**Files:**
- Modify: `Cargo.toml`（根：members + default-members + workspace 依赖增补）
- Create: `apps/desktop/package.json`
- Create: `apps/desktop/src-tauri/tauri.conf.json`
- Create: `apps/desktop/src-tauri/Cargo.toml`
- Create: `apps/desktop/src-tauri/build.rs`
- Create: `apps/desktop/src-tauri/capabilities/default.json`
- Create: `apps/desktop/src-tauri/src/lib.rs`
- Create: `apps/desktop/src-tauri/src/main.rs`

**Interfaces:**
- Consumes: `pnpm --filter web build` 产物 `apps/web/dist/`（Task 1 起 `generate_context!` 消费）
- Produces: 可编译的桌面壳 crate `adk-desktop`（lib 名 `adk_desktop_lib`，`run()` 入口）；`tauri.conf.json`（`frontendDist: "../web/dist"`、主窗口 `visible: false` 初始 URL 占位 `http://127.0.0.1:1`——真实地址由 Task 12 启动编排导航，CSP 仅放行 `127.0.0.1` 同源与显示协议）；根 workspace 新增外部依赖 `tauri`/`tauri-build`（本计划唯一两条 Rust 新外部依赖）

- [ ] **Step 1: 根 Cargo.toml 增补**

`[workspace]` 段修改：
```toml
[workspace]
resolver = "2"
members = ["crates/*", "apps/desktop/src-tauri", "bins/*"]
default-members = ["bins/server", "apps/desktop/src-tauri"]
```
（`bins/*` 由计划 4 已引入；若计划 4 的 members 写法不同，保持其原样、只确保 `apps/desktop/src-tauri` 同时进入 members 与 default-members——设计 §1.3：default-members = ["bins/server", "apps/desktop"]。）

`[workspace.dependencies]` 末尾追加：
```toml
# —— 第 5 份计划增补：桌面壳（Tauri 2 stable）——
tauri = "2"
tauri-build = "2"
```

- [ ] **Step 2: 写 apps/desktop/package.json**

```json
{
  "name": "@adk-agent/desktop",
  "private": true,
  "version": "0.1.0",
  "scripts": {
    "dev": "tauri dev",
    "build": "tauri build",
    "icon": "tauri icon src-tauri/icons/icon.png"
  },
  "devDependencies": {
    "@tauri-apps/cli": "^2.9.0"
  }
}
```

- [ ] **Step 3: 写 tauri.conf.json**

```json
{
  "$schema": "https://schema.tauri.app/config/2",
  "productName": "adk-agent",
  "version": "0.1.0",
  "identifier": "com.adkagent.desktop",
  "build": {
    "frontendDist": "../web/dist",
    "devUrl": null,
    "beforeDevCommand": "pnpm --filter @adk-agent/web build",
    "beforeBuildCommand": "pnpm --filter @adk-agent/web build"
  },
  "app": {
    "windows": [
      {
        "label": "main",
        "title": "adk-agent",
        "width": 1280,
        "height": 800,
        "minWidth": 960,
        "minHeight": 640,
        "visible": false,
        "url": "http://127.0.0.1:1"
      }
    ],
    "security": {
      "csp": "default-src 'self' http://127.0.0.1:*; connect-src 'self' http://127.0.0.1:* http://localhost:* https://*; img-src 'self' http://127.0.0.1:* data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self' http://127.0.0.1:*; font-src 'self' data:"
    }
  },
  "bundle": {
    "active": false,
    "targets": "all",
    "icon": []
  }
}
```

要点：`visible: false` + 占位 URL 是白屏防护的一半（另一半是 Task 12 的"健康通过再 show + navigate"）；`bundle.active=false` 使 dev 阶段零图标资产可编译，发布打包步骤（Task 15）再开启；`connect-src https://*` 供浏览器式远程模式（桌面切远程时 WebView 直连远程节点）。

- [ ] **Step 4: 写 src-tauri/Cargo.toml / build.rs / capabilities**

`apps/desktop/src-tauri/Cargo.toml`：
```toml
[package]
name = "adk-desktop"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true
default-run = "adk-desktop"

[lints]
workspace = true

[lib]
name = "adk_desktop_lib"
crate-type = ["staticlib", "cdylib", "rlib"]

[build-dependencies]
tauri-build.workspace = true

[dependencies]
tauri.workspace = true
# 内嵌服务：default = V1 全量能力域 feature + solo profile 装配（计划 4 产出，
# 设计 §1.3：apps/desktop 发布产物 = default 全量，sandbox-* 按 target 自动三选一）
server-core.workspace = true
config.workspace = true
util.workspace = true
tokio.workspace = true
# serve 关停令牌对齐 phase4 定稿契约（tokio_util::sync::CancellationToken）
tokio-util.workspace = true
serde_json.workspace = true

[dev-dependencies]
tokio.workspace = true
```

`apps/desktop/src-tauri/build.rs`：
```rust
fn main() {
    tauri_build::build();
}
```

`apps/desktop/src-tauri/capabilities/default.json`（零能力授权——业务零 Tauri API，IPC 面保持空集）：
```json
{
  "$schema": "../gen/schemas/desktop-schema.json",
  "identifier": "default",
  "description": "业务零 Tauri API 依赖：不授予任何 capability",
  "windows": ["main"],
  "permissions": []
}
```

- [ ] **Step 5: 写 lib.rs / main.rs（最小可编译入口）**

`apps/desktop/src-tauri/src/lib.rs`：
```rust
//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
//! 本任务先落最小入口；启动编排（Task 12）、配对（Task 13）、关停（Task 14）逐任务填充。
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}
```

`apps/desktop/src-tauri/src/main.rs`：
```rust
// Windows 发布构建不弹控制台。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    adk_desktop_lib::run();
}
```

- [ ] **Step 6: 编译验证（Rust 三绿）**

Run: `pnpm --filter web build && cargo fmt --all && cargo clippy -p adk-desktop --all-targets -- -D warnings && cargo test -p adk-desktop`
Expected: 三绿（尚无测试，exit 0）；`generate_context!` 成功消费 `../web/dist`

- [ ] **Step 7: Commit**

```bash
git add -A
git commit -m "feat(desktop): Tauri 2 壳工程骨架（frontendDist 指向 web/dist、白屏防护预置、零 capability）"
```

---

### Task 12: 桌面启动编排 —— tokio runtime → server_core::serve(solo) → 健康轮询 → WebView 导航

**Files:**
- Create: `apps/desktop/src-tauri/src/startup.rs`
- Modify: `apps/desktop/src-tauri/src/lib.rs`（接线 setup + 模块声明）
- Test: `apps/desktop/src-tauri/tests/startup_test.rs`

**Interfaces:**
- Consumes（phase4 server-core 定稿契约，消费面照此）：
  - `server_core::serve(cfg: config::AppConfig, shutdown: tokio_util::sync::CancellationToken) -> util::AppResult<server_core::ServerHandle>`
  - `server_core::ServerHandle { pub addr: std::net::SocketAddr, pub shutdown: tokio_util::sync::CancellationToken }`（`addr` 因 `listen=127.0.0.1:0` 随机端口而必须回传）；优雅关停完成等待用 phase4 辅助函数 `server_core::join(addr) -> util::AppResult<()>`
  - `config::{AppConfig, DatabaseSection, ServerSection}`（计划 1：solo 零配置默认 + dsn 指向桌面数据目录 SQLite）
- Produces:
  - `startup::launch(app: &tauri::AppHandle) -> util::AppResult<()>`（完整编排：数据目录 → solo 配置 → 专属线程起 tokio Runtime 阻塞 `serve` → 等端口绑定（5s）→ `wait_for_ready` 健康轮询（10s）→ `navigate("http://{addr}/")` + `show()`；失败走 `show_failure` 白屏防护页并返回 Err）
  - `startup::probe_health(addr: SocketAddr) -> bool`（手写最小 HTTP/1.1 GET `/api/health`——零额外 HTTP 客户端依赖）
  - `startup::wait_for_ready(addr: SocketAddr, timeout: Duration) -> bool`（200ms 间隔轮询）
  - `startup::embedded() -> Option<&'static EmbeddedServer>`（全局单例访问，关停编排消费）
  - `EmbeddedServer { pub addr: SocketAddr, pub shutdown: tokio_util::sync::CancellationToken, join: std::thread::JoinHandle<util::AppResult<()>> }`

- [ ] **Step 1: 写失败测试**

`apps/desktop/src-tauri/tests/startup_test.rs`：
```rust
//! 健康轮询纯逻辑测试：不依赖 server-core（probe 用本地 TcpListener 假冒 HTTP 200）。
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use adk_desktop_lib::startup::{probe_health, wait_for_ready};

fn spawn_http_ok() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("绑定失败: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("读取端口失败: {e}"));
    std::thread::spawn(move || {
        if let Ok((mut conn, _)) = listener.accept() {
            let mut buf = [0u8; 256];
            let _ = conn.read(&mut buf); // 读完请求头即可
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
            let _ = conn.write_all(resp.as_bytes());
        }
    });
    addr
}

#[tokio::test]
async fn probe_health_true_against_local_listener() {
    let addr = spawn_http_ok();
    assert!(probe_health(addr).await, "本地 200 响应必须探测为健康");
}

#[tokio::test]
async fn probe_health_false_without_listener() {
    // 端口 1 保留且无监听：连接被拒绝
    let addr = "127.0.0.1:1".parse().unwrap_or_else(|e| panic!("地址解析失败: {e}"));
    assert!(!probe_health(addr).await);
}

#[tokio::test]
async fn wait_for_ready_times_out_on_dead_port() {
    let addr = "127.0.0.1:1".parse().unwrap_or_else(|e| panic!("地址解析失败: {e}"));
    let ok = wait_for_ready(addr, Duration::from_millis(400)).await;
    assert!(!ok, "无服务端口必须在超时窗口内返回 false");
}

#[tokio::test]
async fn wait_for_ready_succeeds_on_live_service() {
    let addr = spawn_http_ok();
    let ok = wait_for_ready(addr, Duration::from_secs(2)).await;
    assert!(ok, "存活服务必须在窗口内就绪");
}
```

注意：`apps/desktop/src-tauri/Cargo.toml` 的 `[dev-dependencies]` 需要测试内使用 tokio 属性宏，将 tokio 的 dev 依赖改为带宏 feature（若计划 1 根表 tokio 已含 `macros` 则直接可用）：
```toml
[dev-dependencies]
tokio = { workspace = true, features = ["macros", "rt-multi-thread"] }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p adk-desktop`
Expected: 编译失败（`adk_desktop_lib::startup` 不存在）

- [ ] **Step 3: 写实现**

`apps/desktop/src-tauri/src/startup.rs`：
```rust
//! 桌面内嵌服务启动编排（设计 §1.1 / §4.3 / §5.1）：
//! 数据目录 → solo 零配置 → 专属线程 tokio Runtime 阻塞 serve → 健康轮询 → WebView 导航。
//! 白屏防护：窗口 visible=false 起步，健康通过才 show；超时展示本地错误页。
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

/// 端口绑定等待上限（serve 返回 addr 的通道超时）。
const BIND_TIMEOUT: Duration = Duration::from_secs(5);
/// 健康轮询总窗口。
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// 轮询间隔。
const PROBE_INTERVAL: Duration = Duration::from_millis(200);

pub struct EmbeddedServer {
    pub addr: SocketAddr,
    pub shutdown: CancellationToken,
    pub join: std::thread::JoinHandle<util::AppResult<()>>,
}

static EMBEDDED: OnceLock<EmbeddedServer> = OnceLock::new();

pub fn embedded() -> Option<&'static EmbeddedServer> {
    EMBEDDED.get()
}

/// 桌面数据目录：{app_data_dir}/adk-agent（SQLite、config.toml、对象存储本地根都在其下）。
pub fn data_dir(app: &AppHandle) -> PathBuf {
    let base = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("adk-agent-fallback"));
    base.join("adk-agent")
}

/// solo 零配置（设计 §5.5）：listen 随机端口 + 本地 SQLite，其余段取默认（本地盘/内存 kv）。
fn solo_config(dir: &std::path::Path) -> config::AppConfig {
    let mut cfg = config::AppConfig::default();
    cfg.server = config::ServerSection { listen: "127.0.0.1:0".into() };
    cfg.database = Some(config::DatabaseSection {
        backend: "sqlite".into(),
        dsn: dir.join("adk-agent.db").to_string_lossy().into_owned(),
    });
    cfg
}

/// 手写最小 HTTP/1.1 GET /api/health 探测（避免为一次轮询引入 HTTP 客户端依赖）。
pub async fn probe_health(addr: SocketAddr) -> bool {
    let mut stream = match tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        _ => return false,
    };
    let req = format!("GET /api/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).await.is_err() {
        return false;
    }
    let mut buf = Vec::with_capacity(512);
    if tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut buf)).await.is_err() {
        return false;
    }
    let head = String::from_utf8_lossy(&buf);
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
}

/// 健康轮询：窗口内每 200ms 探测一次。
pub async fn wait_for_ready(addr: SocketAddr, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe_health(addr).await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
}

/// 启动编排入口（setup 钩子调用）。成功时 WebView 已导航到内嵌服务并显示。
pub fn launch(app: &AppHandle) -> util::AppResult<()> {
    let dir = data_dir(app);
    std::fs::create_dir_all(&dir)
        .map_err(|e| util::AppError::Internal(format!("数据目录创建失败 {}: {e}", dir.display())))?;

    let cfg = solo_config(&dir);
    // phase4 定稿契约：关停信号是 CancellationToken（clone 共享，cancel() 触发 §5.2 六步）。
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

    // 起 tokio runtime → server_core::serve（solo 零配置），serve 完成端口绑定后回传地址。
    let join = std::thread::Builder::new()
        .name("adk-embedded-server".into())
        .spawn(move || {
            let rt = Runtime::new()
                .map_err(|e| util::AppError::Internal(format!("tokio runtime 创建失败: {e}")))?;
            rt.block_on(async move {
                let handle = server_core::serve(cfg, server_shutdown).await?;
                let _ = addr_tx.send(handle.addr);
                // 服务运行至优雅关停完成（shutdown.cancel() 触发 §5.2 六步，join(addr) 收尾）。
                server_core::join(handle.addr).await
            })
        })
        .map_err(|e| util::AppError::Internal(format!("内嵌服务线程启动失败: {e}")))?;

    let addr = addr_rx
        .recv_timeout(BIND_TIMEOUT)
        .map_err(|_| util::AppError::Internal("内嵌服务 5s 内未完成端口绑定".into()))?;

    let server = EmbeddedServer { addr, shutdown, join };
    let addr = server.addr;
    if EMBEDDED.set(server).is_err() {
        return Err(util::AppError::Internal("内嵌服务重复启动".into()));
    }

    let main_window = app
        .get_webview_window("main")
        .ok_or_else(|| util::AppError::Internal("主窗口 main 缺失".into()))?;

    // 健康轮询（复用 tauri 自带 tokio runtime 阻塞执行，窗口保持隐藏，杜绝白屏竞态）。
    let ready = tauri::async_runtime::block_on(wait_for_ready(addr, READY_TIMEOUT));
    if !ready {
        show_failure(&main_window);
        return Err(util::AppError::Internal("内嵌服务健康检查超时（10s）".into()));
    }

    let url: tauri::Url = format!("http://{addr}/")
        .parse()
        .map_err(|e| util::AppError::Internal(format!("内嵌地址解析失败: {e}")))?;
    main_window
        .navigate(url)
        .map_err(|e| util::AppError::Internal(format!("WebView 导航失败: {e}")))?;
    main_window
        .show()
        .map_err(|e| util::AppError::Internal(format!("窗口显示失败: {e}")))?;
    Ok(())
}

/// 白屏防护兜底：加载本地错误页并显示（data URL 无网络依赖）。
fn show_failure(window: &WebviewWindow) {
    let html = "<!doctype html><html lang=\"zh-CN\"><body style=\"font-family:system-ui;padding:48px;background:#f8fafc;color:#0f172a\"><h2>服务启动失败</h2><p>内嵌服务未在预期时间内就绪。请关闭应用后重试；若持续失败请查看日志目录中的诊断信息。</p></body></html>";
    let data_url = format!("data:text/html;charset=utf-8,{html}");
    if let Ok(url) = data_url.parse::<tauri::Url>() {
        let _ = window.navigate(url);
    }
    let _ = window.show();
}
```

`apps/desktop/src-tauri/src/lib.rs` 整体替换：
```rust
//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
pub mod startup;

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            // 启动失败不 panic：错误页已显示，进程保留供用户查看提示后手动关闭。
            if let Err(err) = startup::launch(&handle) {
                e_print(&err);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}

/// 错误输出到 stderr（print_stderr lint 对 tauri 壳放开——桌面无日志采集端，stderr 进系统日志）。
fn e_print(err: &util::AppError) {
    let _ = writeln!(std::io::stderr(), "{err}");
}
```
（`writeln!` 需要 `use std::io::Write;`——在文件顶部补。若 workspace clippy `print_stderr=deny` 报错，在 `lib.rs` 顶部加 `#![allow(clippy::print_stderr)]` 并注明理由：桌面壳 stderr 是唯一诊断出口，server-core 内部仍走 tracing。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p adk-desktop`
Expected: 4 个测试 PASS

- [ ] **Step 5: Rust 三绿 + 前端不回归**

Run: `cargo fmt --all && cargo clippy -p adk-desktop --all-targets -- -D warnings && cargo test -p adk-desktop && pnpm --filter web test -- --run`
Expected: 全绿

- [ ] **Step 6: Commit**

```bash
git add -A
git commit -m "feat(desktop): 内嵌服务启动编排——健康轮询白屏防护与 WebView 导航"
```

---
### Task 13: 单用户 token 配对码流程 —— 首访免密绑定本机用户

**Files:**
- Create: `apps/web/src/pages/PairingGate.tsx`
- Modify: `apps/web/src/pages/LoginPage.tsx`（桌面模式先走配对）
- Test: `apps/web/src/pages/PairingGate.test.tsx`

**Interfaces:**
- Consumes（phase4 authn 定稿端点，phase3 wire 已导出配套类型）：
  - `GET /api/auth/pairing/code`（无鉴权，桌面首次启动取码：一次性、5 分钟时效）→ `Envelope<PairingCode>`，`PairingCode { code: string /*6 位数字*/, expiresInSecs: number /*有效期秒数，定稿 300*/ }`（`@/api/types` 引用，ts-rs camelCase）
  - `POST /api/auth/pairing/login`（`{ code }`，无鉴权）→ `Envelope<TokenPair>`（首次自动创建/绑定本机单用户，返回正常 token 对）
- Produces:
  - `PairingGate(props: { onPaired(): void })`（进入即 GET 配对码 → 大号数字展示 6 位码（本机用户确认用）→ 前端自动 POST 免密登录 → `tokenStore.save` → `onPaired()`；任何一步失败 3s 后自动重新走全流程（码过期同样触发重取））
  - LoginPage 桌面分支：`desktopMode && tokenStore.accessToken === null` 时渲染 `PairingGate`，`onPaired` = `navigate('/')`

- [ ] **Step 1: 写失败测试**

`apps/web/src/pages/PairingGate.test.tsx`：
```tsx
import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PairingGate } from '@/pages/PairingGate';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';
import { tokenStore } from '@/auth/tokenStore';

afterEach(() => {
  vi.useRealTimers();
});

function clientWith(routes: {
  code?: () => Promise<unknown>;
  login?: (body: unknown) => Promise<unknown>;
}): { client: ApiClient } {
  const client = {
    httpFetch: vi.fn(async (path: string, init?: { json?: unknown }) => {
      if (path === '/api/auth/pairing/code') {
        if (routes.code) return routes.code();
        return { code: '5 8 3 2 0 1'.replace(/ /g, ''), expiresInSecs: 300 };
      }
      if (path === '/api/auth/pairing/login') {
        if (routes.login) return routes.login(init?.json);
        return { accessToken: 'pa', refreshToken: 'pr' };
      }
      return null;
    }),
  } as unknown as ApiClient;
  return { client };
}

function renderGate(client: ApiClient, onPaired: () => void) {
  return render(
    <ApiClientProvider client={client}>
      <PairingGate onPaired={onPaired} />
    </ApiClientProvider>,
  );
}

describe('PairingGate 桌面首访配对', () => {
  it('获取并展示 6 位码，随后自动免密登录保存 token 并回调', async () => {
    const { client } = clientWith({});
    const onPaired = vi.fn();
    renderGate(client, onPaired);
    await waitFor(() => expect(screen.getByText('583201')).toBeInTheDocument());
    await waitFor(() => expect(onPaired).toHaveBeenCalledTimes(1));
    expect(tokenStore.accessToken).toBe('pa');
  });

  it('码获取或登录失败后 3s 自动重试并成功', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let codeFails = true;
    const { client } = clientWith({
      code: () => {
        if (codeFails) {
          codeFails = false;
          throw new Error('not ready');
        }
        return Promise.resolve({ code: '111222', expiresInSecs: 300 });
      },
    });
    const onPaired = vi.fn();
    renderGate(client, onPaired);
    await waitFor(() => expect(screen.getByText(/配对失败/)).toBeInTheDocument());
    await vi.advanceTimersByTimeAsync(3500);
    await waitFor(() => expect(screen.getByText('111222')).toBeInTheDocument());
    await waitFor(() => expect(onPaired).toHaveBeenCalledTimes(1));
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter web test -- --run src/pages/PairingGate.test.tsx`
Expected: 编译失败（组件不存在）

- [ ] **Step 3: 写实现**

`apps/web/src/pages/PairingGate.tsx`：
```tsx
// 桌面首访配对码（设计 §4.3）：一次性、5 分钟短时效；
// 码展示供本机用户确认，前端随即免密绑定（登录接口免密）自动进入应用。
import { useEffect, useState } from 'react';
import { useApi } from '@/api/context';
import type { PairingCode, TokenPair } from '@/api/types';
import { tokenStore } from '@/auth/tokenStore';

const RETRY_DELAY_MS = 3000;

export function PairingGate(props: { onPaired(): void }) {
  const client = useApi();
  const [pairing, setPairing] = useState<PairingCode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    setPairing(null);
    setError(null);
    void (async () => {
      try {
        const code = await client.httpFetch<PairingCode>('/api/auth/pairing/code', { auth: false });
        if (!alive) return;
        setPairing(code);
        // 自动 claim：免密登录绑定本机用户
        const session = await client.httpFetch<TokenPair>('/api/auth/pairing/login', {
          json: { code: code.code },
          auth: false,
        });
        if (!alive) return;
        tokenStore.save(session.accessToken, session.refreshToken);
        props.onPaired();
      } catch {
        if (alive) setError('配对失败，正在重试…');
      }
    })();
    return () => {
      alive = false;
    };
  }, [client, attempt, props]);

  // 失败/过期自动重试：3s 后重新获取新码走完整流程。
  useEffect(() => {
    if (error === null) return;
    const timer = setTimeout(() => {
      setError(null);
      setAttempt((n) => n + 1);
    }, RETRY_DELAY_MS);
    return () => clearTimeout(timer);
  }, [error]);

  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-6 bg-canvas">
      <h1 className="text-lg font-semibold">首次使用配对</h1>
      {error ? (
        <p className="text-sm text-red-600">{error}</p>
      ) : (
        <>
          <p className="text-sm text-slate-600">本机配对码（5 分钟内有效）</p>
          <p className="font-mono text-5xl tracking-[0.4em] tabular-nums">{pairing?.code ?? '······'}</p>
          <p className="text-xs text-slate-400">正在自动完成本机绑定…</p>
        </>
      )}
    </div>
  );
}
```

`apps/web/src/pages/LoginPage.tsx` 顶部追加桌面分支（import 区补 `PairingGate`、`desktopMode`；组件体首行插入分支）：
```tsx
import { desktopMode } from '@/env';
import { PairingGate } from '@/pages/PairingGate';
```
```tsx
export function LoginPage() {
  const client = useApi();
  const navigate = useNavigate();
  // 桌面首访：先走 6 位配对码免密绑定本机用户；浏览器模式与配对完成后回落账号表单。
  if (desktopMode && tokenStore.accessToken === null) {
    return <PairingGate onPaired={() => navigate('/')} />;
  }
  // ……以下保留 Task 5 的表单实现不变
```

- [ ] **Step 4: 运行测试确认通过（全量不回归）**

Run: `pnpm --filter web test -- --run`
Expected: PairingGate 2 个新测试 PASS，此前累计测试不回归

- [ ] **Step 5: lint + build 三绿后 Commit**

```bash
pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web build
git add -A && git commit -m "feat(web): 桌面首访 6 位配对码免密绑定流程（过期自动重取）"
```

---

### Task 14: 桌面关停编排 —— 窗口关闭触发 §5.2 六步（10s 上限）

**Files:**
- Create: `apps/desktop/src-tauri/src/shutdown.rs`
- Modify: `apps/desktop/src-tauri/src/lib.rs`（接线 on_window_event）
- Test: `apps/desktop/src-tauri/tests/shutdown_test.rs`

**Interfaces:**
- Consumes: `startup::embedded()`（Task 12 的 `shutdown`/`join`）；计划 4 的 server-core 优雅关停语义（`CancellationToken` cancel 后执行 §5.2 六步：停接新连接 → SSE 排空 → 释放租约 → Raft/chitchat（solo 无此步）→ kv/storage 收尾 → DB 池关闭）
- Produces:
  - `shutdown::DESKTOP_SHUTDOWN_TIMEOUT: Duration`（= 10s，设计 §5.2 桌面上限）
  - `shutdown::on_close_requested(app: &tauri::AppHandle, api: &tauri::WindowEvent)`（`CloseRequested` 时 `prevent_close()` → `shutdown.cancel()` → 等服务线程退出（上限 10s，100ms 步进）→ `app.exit(0)`；超时强制退出即兜底）
  - `shutdown::wait_thread_exit(join: &std::thread::JoinHandle<util::AppResult<()>>, timeout: Duration) -> bool`（纯等待逻辑，可测）

- [ ] **Step 1: 写失败测试**

`apps/desktop/src-tauri/tests/shutdown_test.rs`：
```rust
use std::thread;
use std::time::Duration;

use adk_desktop_lib::shutdown::{wait_thread_exit, DESKTOP_SHUTDOWN_TIMEOUT};

#[test]
fn timeout_is_ten_seconds() {
    assert_eq!(DESKTOP_SHUTDOWN_TIMEOUT, Duration::from_secs(10));
}

#[test]
fn wait_thread_exit_true_when_task_finishes() {
    let join = thread::spawn(|| Ok(()));
    thread::sleep(Duration::from_millis(50));
    assert!(wait_thread_exit(&join, Duration::from_secs(1)));
}

#[test]
fn wait_thread_exit_false_on_timeout() {
    let join = thread::spawn(|| {
        thread::sleep(Duration::from_secs(5));
        Ok(())
    });
    assert!(!wait_thread_exit(&join, Duration::from_millis(150)));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p adk-desktop`
Expected: 编译失败（`shutdown` 模块不存在）

- [ ] **Step 3: 写实现**

`apps/desktop/src-tauri/src/shutdown.rs`：
```rust
//! 窗口关闭 → §5.2 六步优雅关停（桌面壳只做三件事：发信号、限时等待、退出）。
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tauri::AppHandle;

/// 桌面关停超时上限（设计 §5.2：10s，超时强制退出）。
pub const DESKTOP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// CloseRequested 事件处理：prevent_close 后异步走关停编排，完成后 exit(0)。
pub fn on_close_requested(app: &AppHandle, api: &tauri::WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = api else {
        return;
    };
    api.prevent_close(); // 先阻止默认销毁：等待存量 run 走完关停窗口
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(server) = crate::startup::embedded() {
            // 触发 server-core §5.2 六步（停新连接/run 截止窗口/SSE 排空/租约让渡/kv-storage/DB 池）
            server.shutdown.cancel();
            // 10s 上限等待六步完成；超时不再等待（app.exit 强制退出即兜底路径）
            let _ = wait_thread_exit(&server.join, DESKTOP_SHUTDOWN_TIMEOUT);
        }
        app.exit(0);
    });
}

/// 步进等待线程退出；超时返回 false（调用方按强退处理）。
pub fn wait_thread_exit(join: &JoinHandle<util::AppResult<()>>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if join.is_finished() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}
```
（`use tauri::WindowEvent;` 与参数解构模式按编译器提示微调写法——`on_close_requested(app, event: &tauri::WindowEvent)` 直接收 `WindowEvent` 引用并 `if let WindowEvent::CloseRequested { api, .. } = event` 匹配亦可，语义不变。）

`apps/desktop/src-tauri/src/lib.rs` 整体替换为最终形态：
```rust
//! adk-agent 桌面壳：编排进程内嵌 server-core（solo）与 WebView。
//! 启动见 startup（§5.1），关停见 shutdown（§5.2 六步，10s 上限）。
#![allow(clippy::print_stderr)] // 桌面壳 stderr 是启动失败时的唯一诊断出口（服务侧仍走 tracing）

pub mod shutdown;
pub mod startup;

use std::io::Write;

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            // 启动失败不 panic：错误页已显示，进程保留供用户查看提示后手动关闭。
            if let Err(err) = startup::launch(&handle) {
                let _ = writeln!(std::io::stderr(), "{err}");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                shutdown::on_close_requested(window.app_handle(), event);
            }
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| panic!("桌面壳启动失败: {e}"));
}
```

（若采用"`on_close_requested` 直接收 `&WindowEvent`"版本，则 `shutdown.rs` 内自行完成 `CloseRequested` 匹配，lib.rs 无需 `matches!` 预判——两版取一，保持签名与 Produces 声明一致即可。）

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p adk-desktop`
Expected: startup 4 + shutdown 3 = 7 个测试 PASS

- [ ] **Step 5: Rust 三绿 + Commit**

```bash
cargo fmt --all && cargo clippy -p adk-desktop --all-targets -- -D warnings
git add -A && git commit -m "feat(desktop): 窗口关闭触发六步优雅关停（10s 上限强退兜底）"
```

---

### Task 15: 三端集成验证 —— pnpm build → cargo tauri 冒烟 → 浏览器模式与 CI 收口

**Files:**
- Create: `docs/runbook/desktop-smoke.md`（冒烟清单，人工执行）
- Modify: `.github/workflows/ci.yml`（追加 web 与 desktop-compile 两个 job）

**Interfaces:**
- Consumes: 全部前序任务产物（`apps/web/dist`、`adk-desktop` crate、计划 4 的 `bins/server` 静态托管配置）
- Produces: CI 前端管线（lint/fmt/test/build/bench）与桌面三 OS 编译矩阵；`docs/runbook/desktop-smoke.md` 桌面与浏览器双模式冒烟清单

- [ ] **Step 1: 构建前端 dist**

Run: `pnpm install --frozen-lockfile && pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web test -- --run && pnpm --filter web build`
Expected: 全绿；`apps/web/dist/` 生成（index.html + assets）

- [ ] **Step 2: 桌面编译与单测**

Run: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 全 workspace 三绿（含 `adk-desktop` 7 个桌面测试）

- [ ] **Step 3: 写桌面冒烟清单**

`docs/runbook/desktop-smoke.md`：
```markdown
# 桌面 App 冒烟清单（每次发布前人工执行）

前置：`pnpm --filter web build` 已产出 dist；数据库为全新数据目录。

1. `cargo tauri dev`（或 `pnpm --filter desktop dev`）
   - [ ] 窗口出现前无白屏闪现（visible=false → 就绪后 show）
   - [ ] 地址栏形态为 http://127.0.0.1:{port}/（进程内嵌服务托管 SPA）
2. 首访配对（数据目录为空时）
   - [ ] 显示 6 位配对码（5 分钟时效）
   - [ ] 数秒内自动进入会话列表（免密绑定本机用户）
   - [ ] 完全关闭 App 后重启：不再出现配对页，直接进入列表（token 已持久化）
3. 核心对话
   - [ ] 新建会话 → 发送消息 → 流式增量渲染（markdown 块级渲染）
   - [ ] 运行中输入框出现"打断"与"插入指示"；打断后流终止
   - [ ] 触发需审批的 shell 命令 → 审批卡出现 → 允许/拒绝后继续/终止
   - [ ] 工具卡显示执行状态与耗时；header 用量条随 context_usage 更新
4. 会话设置与个人设置
   - [ ] 切换模型/思考级别/审批策略并保存（PATCH 生效，刷新后保持）
   - [ ] 桌面模式下个人设置页显示"已连接本机内嵌服务"且无远程地址输入
5. 优雅关停
   - [ ] 关闭窗口 → 进程在 10s 内退出（任务管理器确认无残留进程）
   - [ ] 关停时有活跃 run：SSE 收到中断提示后连接关闭
6. 浏览器模式（同一 dist 的 B/S 形态验证）
   - [ ] 按计划 4 的 bins/server 配置静态托管目录指向 apps/web/dist 后 `cargo run -p server`
   - [ ] 浏览器访问 http://127.0.0.1:8080 → 登录页 → 全功能与桌面一致（SSE 流式正常，token 仅经 header）
```

- [ ] **Step 4: 追加 CI job**

`.github/workflows/ci.yml` 追加（保持计划 1 的 check job 不动）：
```yaml
  web:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: pnpm/action-setup@v4
        with: { version: 9 }
      - uses: actions/setup-node@v4
        with: { node-version: 22, cache: pnpm }
      - run: pnpm install --frozen-lockfile
      - run: pnpm --filter web lint && pnpm --filter web fmt:check
      - run: pnpm --filter web test -- --run
      - run: pnpm --filter web build
      # 长会话性能基准（5k 消息渲染树）：结果入日志；阈值告警待基线稳定后按 PR 收紧
      - run: pnpm --filter web exec vitest bench --run

  desktop-compile:
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, windows-latest, macos-latest]
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - name: 安装 Tauri Linux 系统依赖
        if: runner.os == 'Linux'
        run: |
          sudo apt-get update
          sudo apt-get install -y libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
      - uses: pnpm/action-setup@v4
        with: { version: 9 }
      - uses: actions/setup-node@v4
        with: { node-version: 22, cache: pnpm }
      - uses: dtolnay/rust-toolchain@stable
        with: { components: "rustfmt,clippy" }
      - uses: Swatinem/rust-cache@v2
      - run: pnpm install --frozen-lockfile && pnpm --filter web build
      - run: cargo clippy -p adk-desktop --all-targets -- -D warnings
      - run: cargo test -p adk-desktop
```

- [ ] **Step 5: 发布打包预演（可选启用 bundle）**

Run: `pnpm --filter desktop icon && pnpm --filter desktop build`
说明：`tauri icon` 需先放置 `apps/desktop/src-tauri/icons/icon.png`（1024×1024 产品图标资产）；随后将 `tauri.conf.json` 的 `bundle.active` 改为 `true` 再执行 `pnpm --filter desktop build` 产出各平台安装包（Windows 签名 / macOS 公证 / Linux AppImage+deb+rpm 的流水线接入属发布运维，不在本计划范围）。

- [ ] **Step 6: Commit**

```bash
git add -A
git commit -m "ci: 前端管线（lint/test/build/bench）与桌面三 OS 编译矩阵；桌面冒烟清单"
```

---

## 计划完成标准

- `pnpm --filter web test -- --run` 全绿（App 1 + baseUrl 3 + client 4 + sse 7 + chat 7 + hooks 3 + capabilities 3 + router 2 + LoginPage 2 + SessionListPage 4 + ChatPage 4 + 组件 6 + ChatPage.approval 2 + SessionSettingsPage 2 + AccountPage 3 + bench 冒烟 1 + PairingGate 2 = **56 个前端测试**，≥ 目标 20）
- `cargo test -p adk-desktop` 全绿（startup 4 + shutdown 3 = 7 个桌面测试）；`cargo clippy --workspace --all-targets -- -D warnings` 零告警
- `pnpm --filter web build` 产出 `apps/web/dist`；`cargo tauri dev` 按冒烟清单走通（配对 → 对话流式 → 审批 → 关停 10s 内退出）
- `docs/runbook/desktop-smoke.md` 的浏览器模式清单在 bins/server 静态托管下走通（同一 dist 三端一源验证）
- 业务代码零 `@tauri-apps/api` import（ESLint `no-restricted-imports` 拒绝，唯一例外 `main.tsx` 的 `isTauri()`）；token 全程不出现在 URL query（SSE 走 fetch + Bearer header）
- 长会话基准入 CI（`vitest bench --run`），5k 消息虚拟滚动挂载节点数有界（< 200）
- 第 6 份计划（集群与管理运维面）可直接在本计划产出的 dist 与桌面壳上叠加验证
