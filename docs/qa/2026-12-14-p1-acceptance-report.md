# P1 Phase 验收报告 · A1 组织与权限基座

- 出具：QA Agent，2026-12-14
- 依据：测试计划 v1.9（入库版 `docs/qa/2026-12-13-p1-test-plan.md`，已核对与 QA 侧最新一致）；T1.6 终验判定 `latest.txt t1.6-rerun | fmt=0 clippy=0 ws-test=0 FAILED=0 pnpm=0/0/0 | 结论:绿`；全部结论基于 HEAD 级只读实测（提交面 `9e653c5`），非转述
- 提交面：P1 共 **10 笔提交**全部「验证绿后落盘」——后端 6 笔（`01cc3ee`/`3b9097d`/`36c36b1`/`22e17ab`/`c8bf132`/`c2d415d`）+ 文档批 `59a8bab` + 前端 2 笔（`2aaa6b3`/`c43699a`）+ T1.6 清理批 `9e653c5`，均无智能体署名

## 门禁 1 · Rust 三绿 — **Pass**

`fmt --check`=0 / `clippy --workspace --all-targets -- -D warnings`=0 / `cargo test --workspace -j4 --no-fail-fast` FAILED=0（latest.txt `t1.6-rerun` 行，DevOps 终验实测）。清理批 55 文件（fmt 机械修 + clippy 26+ 处精修）经复跑独立裁决。

## 门禁 2 · 前端三绿 — **Pass**

pnpm test/lint/build = 0/0/0，共三轮判定：`fe1-commit1`（22:02:18）、`fe1-commit2`（23:02:11）、`t1.6-rerun` 复核——全绿。全量 vitest 853 例，零新 npm 依赖（图标 SVG 内联，遵守 A1 约束）。

## 门禁 3 · 指定测试 — **Pass（逐条）**

| 测试文件 | 计划用例 | 实测 |
|---|---|---|
| `org_migration_test.rs` | 4 条（TC-MIG-01~04） | **4/4** 用例名对应 + 全绿；另含 `down_keeps_rollback_chain_runnable` 额外回滚链用例（加分） |
| `tenant_team_routes_test.rs`（原 org_routes） | 12 条（TC-RT-01~12） | **12/12** 用例名一一对应 + 全绿 |
| `context_test.rs` | 6 条（TC-CT-01~06） | **6/6** + 全绿 |

位置偏差备注（非缺失）：`pairing_first_run_bootstraps_local_org` 落 `http_flow_test.rs:1249`（计划登记 admin-cli tests）；`serve_has_no_default_tenant_dependency` 落 `server-core/src/lib.rs:3806` 内联（计划登记 tests/serve_test.rs）；`bootstrap_creates_platform_admin_with_memberships` 在 `cli_test.rs`（与计划一致）。三条均全绿。

## 门禁 4 · 文档对账 — **Pass**

- **D10 登记**：总体设计 §0.1 决策表 D10 行在位（三域模型、tenant_team 命名、30 码、错误码语义名、users 全局化、双 scope 角色保护）；§4.1 权限码行「以 A1 spec §3.1 为准（D10）」在位；
- **计划 checkbox 对账**：48 步全勾 + 对账注记逐提交映射（Task→提交哈希）；**31→30 码笔误已修正**（CATALOG 行注明「QA 对账笔误修正：平台 5/租户 10/团队 15」）；
- **测试计划入库**：v1.9（含改名映射、SCN-1213-01、TC-BOOT-04，57 条用例）已核对与 QA 侧最新一致；
- **偏差清单**：test_support `add_user`/`login` 已补齐（TC-DOC-04a 撤销）；artifact/session 涟漪提交归属已在提交正文注明（TC-DOC-04b ✓）。

## 门禁 5 · 回归覆盖 — **Pass（逐格核对结论）**

- **提取器失败语义（TC-MTX-01）**：`context.rs` 实测与 spec §5.1 逐条一致——PlatformAdmin 非管理员→403、TenantCtx 非成员/不存在→404（防探测合并）、TeamCtx 不存在/已归档/非成员→404、`ctx.require` 缺码→403、平台管理员无隐式旁路语义在位；
- **错误码语义（TC-MTX-02）**：4705/4702/4701 按**码值**断言在位（400 信封映射注释）；登录 2003 防探测（http_basic_test :484 + authn 注释）；**approve 终版三格**（SCN-1213-01）：未知 id→4101 幂等回执防枚举（run.rs `approval_pending_exists` 判别）、存在但会话不可写→403（§4.2 写行）、有权→0 决策落 store；
- **C3=B 终裁落地（TC-MTX-08b）**：`sessions.rs` list 纯成员语义（无 `require(SESSION_CREATE)` 入口码，注释明示「session:create 只守新建」）；新建/上传持码门控在位；**B 判别断言在位**（`tenant_team_routes_test.rs:729`「成员缺 session:create 但有授权 → 列表 200 可见」）；
- **迁移子行保留（TC-MIG-03/04）**：全绿判定 + 断言面（子行计数/外键检查/回填映射）在计划核对清单内；
- **资源矩阵（TC-MTX-03）**：provider 全格 17 断言（TC-RT-09）+ 共享 `can_use_resource` 判定路径 + engine_test 矩阵逐格 + CATALOG 码一致性；
- **今日缺陷回归必查**：QA-DEF-P1-01~06 全数核验修复在位（见缺陷台账）。

## 前端 UI 质量核对（TC-FE-04）— **Pass**

- 组件层四件在位：`feIcons`（SVG 子集零新依赖）/`ui-data`（Toolbar/DataTable/Pagination/EmptyState/Skeleton/Tag/IconBtn）/`ui-feedback`（toast store + Toaster + ConfirmDialog）/`PermCheckTree`（scope→kind 分组树 + 30 码中文表）；
- 六页 cortex 参照模式抽查：TenantsPage 含 Toolbar/DataTable/EmptyState/Pagination 引用 8 处；Frontend 交接声明与 vitest 853 全绿判定（含 Tag 化/IconBtn aria-label/toast-error/confirm 文案断言）支撑全页达标判定；
- `index.css` 补 `.btn-danger`（PM 已批样式收尾）。

## 前端降级回归（TC-FE-05）— **Pass**

`Sidebar.test.tsx` 降级断言（无团队空态不发请求/无码禁建+tooltip/404 防探测文案）+ 六页调用点签名适配 + `client.ts` 四调用点（会话列表/新建/models/upload）团队前缀——`client.new.ts` 页面侧 diff 与 FE1a 清单一致（Commit 1/2 提交正文逐项核对）；`org.ts` 手写类型已删（ts-rs 生成物接替，C1 版 PermItemDto 含 parentId/可空 scope）；`orgTestHarness`→`tenantTeamTestHarness` 改名完成零残留。

## 缺陷台账（QA-DEF-P1）— **全部 Closed**

| ID | 级别 | 状态 | 关闭依据 |
|---|---|---|---|
| QA-DEF-P1-01（4705 校验序） | P1 | **Closed** | `tenant_team.rs` add_team_member 校验序注释明示「§5.4 成员资格先于角色参数」，4705 断言绿 |
| QA-DEF-P1-02（approve 分支序） | P1 | **Closed** | run.rs 判别重排 + :728/:751 断言终版绿 |
| QA-DEF-P1-03（visibility 路由后缀） | P1 | **Closed** | 测试补 `/visibility` 后缀走 sharing 正确端点，matrix 17 断言绿 |
| QA-DEF-P1-04（native_ownership 兜底） | P1 | **Closed** | 判别与 resolve_pending 同口径补兜底，native_inbox 用例绿 |
| QA-DEF-P1-05（:751 断言笔误） | P3 | **Closed** | 断言改比 code 3001，绿 |
| QA-DEF-P1-06（三处编译笔误） | P3 | **Closed** | 修复落盘，t1.6-rerun 编译面全绿 |

## 观察项（备注级，不阻塞验收）

1. skill/mcp_server 资源矩阵无独立路由级抽格——共享 `can_use_resource` 判定路径 + engine_test §4 矩阵逐格 + CATALOG 码一致性兜底，覆盖充分（后续 A2/B 期扩资源时建议补路由级抽格）；
2. `shell_standing_allow_writes_audit_entry` Windows SQLite 并行写偶发（单跑恒绿 ×2，根治另立项）；
3. TC-MTX-08e / C2：`SessionCreateBody` snake_case 维持现状，**B 期模型选择器上线时必须加 `rename_all="camelCase"` + alias，不得延期**；
4. 引导测试两条位置与计划登记偏差（见门禁 3 备注）。

## 遗留风险（明确不做的项，呈 owner 排期决策）

1. MySQL/PG 迁移未实测（本轮仅 SQLite，三方言写法）；
2. 桌面端端到端联调未覆盖（配对引导 TC-BOOT-02 单测为准）；
3. `GET /api/files/{id}` 团队反查缺口（attachments 无 team_id，现口径属主∨平台管理员）；
4. 租户改名/停用端点（前端「如实不做」对应的后端能力）；
5. perm 层级播种（现无层级，前端分组树）；
6. workspace unused deps 清理（8 条）；
7. `GET people` 前端共享选人面板接入。

## 结论

**Pass。** 五条门禁全部通过、缺陷清零、10 笔提交全部验证绿后落盘、提交纪律合规（显式路径/无署名/禁入项未入库/`data/` 与 `adk-agent.db` 未触碰）。**建议 PM 宣布 P1 Phase Accepted 并关闭**；遗留风险 7 项与观察项 4 条随 Phase 报告呈 owner 排期决策。
