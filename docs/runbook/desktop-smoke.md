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

---

## 自动化覆盖与本机执行登记（2026-12-05，Windows 11 / feat/phase5-frontend）

### CI 自动化覆盖（无需人工）

| 覆盖面 | CI job | 内容 |
| --- | --- | --- |
| 前端管线 | `web` | lint + fmt:check + test（87 测试）+ build + `vitest bench --run`（5k 消息基准入日志） |
| 桌面编译 | `desktop-compile` | Ubuntu / Windows / macOS 三 OS 编译矩阵：`cargo clippy -p adk-desktop --all-targets -- -D warnings` + `cargo test -p adk-desktop` |
| Rust 主线 | `check` | 全 workspace fmt/clippy/test（含 adk-desktop 7 个桌面测试） |

### 本机已执行的自动化冒烟

- 前端全绿链：`pnpm install --frozen-lockfile && pnpm --filter web lint && pnpm --filter web fmt:check && pnpm --filter web test -- --run && pnpm --filter web build` → 全绿（20 文件 / 87 测试），`apps/web/dist` 产出。
- Rust 全 workspace 三绿：`cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` + `cargo test --workspace` → 全绿（含 adk-desktop 7 个桌面测试）。
- 桌面编译冒烟：`cargo tauri build`（bundle.active=false，仅产出 exe，不打安装包）→ 编译链接成功（见 Task 5-15 报告）。
- 浏览器模式冒烟（第 6 节）：`ADK_MASTER_KEY=<64 位 hex> ADK_SERVER__LISTEN=127.0.0.1:8080 cargo run -p server`（仓库根执行）→ `GET /` 返回 SPA index.html（text/html）、`GET /api/health` 返回统一信封 `{code:0, data:{status:"ok", capabilities:[...]}}`、`GET /assets/index-*.js` 返回与本次 `pnpm --filter web build` 产物同 hash 的主 chunk——三端一源（同一 dist）验证成立。
- 端口配置说明：零配置默认监听 `127.0.0.1:0`（随机端口，桌面内嵌形态）；浏览器模式固定端口用 `ADK_SERVER__LISTEN=127.0.0.1:8080` env（或 config.toml `[server] listen`）覆盖，即第 6 节清单中"8080"的来源。主密钥 `ADK_MASTER_KEY`（64 位 hex = 32 字节）为必填启动条件，缺失时 serve 报"环境变量 ADK_MASTER_KEY 未设置"回滚退出。

### 待人工执行的项

第 1-5 节为 GUI 交互清单（窗口白屏、配对码、流式渲染、审批卡、10s 关停体感），须人工按上表逐项勾选；第 6 节的服务端可达性已自动化冒烟，浏览器内人工操作项（登录页 → 全功能对话）仍须人工复核。
