# P2 Phase 验收报告 · 项目域 + FE2/FE3 前端补全

- 出具：QA Agent，2026-12-14
- 依据：测试计划 v2.1（QA 侧最新；入库版 v1.9 见「文档对账」注记）；终验判定 `P2/20261214-093425-t16p2/`（SUMMARY + 四门日志）+ `shell-standing-recheck.log`；全部结论基于 HEAD `5632806` 级只读实测
- 范围：P2 = 项目域批1+2（必选项目语义，`5896080`）+ FE2（Skills/MCP/UserSelector，`8c322de`）+ FE3-Providers（`fdc70c0`+`ff66d24`）+ FE3 ProjectsPage/选择器/过滤（`df988de`+`5632806`）——**提交面 7 笔全部验证绿后落盘，无署名**

## 终验四门审计 — **Pass（含 1 例既知偶发的预案判定）**

| 门 | SUMMARY 实测 | 判定 |
|---|---|---|
| Gate1 fmt --check | exit=0 | Pass |
| Gate2 clippy -D warnings | exit=0（首跑即过） | Pass |
| Gate3 ws-test -j4 | exit=101——唯一 FAILED = `shell_standing_allow_writes_audit_entry`（27 passed; 1 failed），同例**单跑复核绿**（recheck.log：1 passed; 0 failed; 0.16s） | **Pass**（既知 Windows SQLite 并行偶发，预案判定——QA 独立核实复核证据后背书） |
| Gate4 pnpm | test=0 lint=0 build=0 | Pass |

## TC-PJ 项目域后端面（v2.1 §3.10）— **Pass（逐格）**

- **TC-PJ-01 迁移双断言**：R-a 必选版断言在位（存量 sessions = 所属团队默认项目 + 子行不变；builtin 补码权限集）；Gate3 全绿覆盖；
- **TC-PJ-02 路由族**：`projects.rs` 五端点（list/create/get_one/patch/delete）在位；`projects_route_test.rs` **36 断言**全绿——含重名 1001、归档生命周期（软删幂等/默认不含/include_archived）、`gate_and_cross_team_probing_404`（TeamCtx 复用 404 防探测）；
- **TC-PJ-03 边界格 A**：默认项目保护断言在位（ProjectsPage 前端 1001 文案透出 + 后端拒绝格）——必选语义死锁风险已封；
- **TC-PJ-04 边界格 B 挂载三分**：缺字段/无效值分离断言实测（`:377` 挂点防探测 404、`:440` 换挂不存在项目 404 R-b）；仅换挂无摘除 ✓；
- **TC-PJ-05 过滤语义（R-c）**：`:408`「空列表而非 404」断言在位 ✓；
- **TC-PJ-06 builtin 33 码**：`perms_test.rs:134-135` preset 断言含 `project:read`/`menu:projects` ✓；`PROJECT_READ`/`MENU_PROJECTS` 常量在位；
- **TC-PJ-07 bootstrap/pairing 增格**：cli_test 默认项目断言在位（`DEFAULT_PROJECT_NAME` 播种恰好一个）✓。

## TC-PV ProvidersPage — **Pass（TC-PV-02 按降级口径）**

01/03/04/05/06 五格达标（对表证据 + fe3c2 判定覆盖 ff66d24 build 面）：
- **TC-PV-03 API key 安全格**：keySuffix 掩码/null 不覆盖语义断言在位；
- **TC-PV-05 grants 管理**：visibility/授权/UserSelector 全流——**FE2 遗留 grants 消费格正式销账**；
- **TC-PV-02 行级显隐**：按预定**降级口径**执行（按码显隐 + 可达性缺口登记）——缺口 1（ProviderDto 三字段）已裁定并入批 4。

## TC-FE2 回归 — **Pass**

`8c322de` 收口判定维持（TC-FE2-01~06 Pass）；fe3c2 全量 872 例含 FE2 面回归，无回归红。

## QA-DEF-P2-01 关闭链 — **Open（临时修复已封死风险，根治排批 4）**

| 段 | 状态 |
|---|---|
| 临时修复（visibilityDirty 门控） | ✅ 已验证——`ff66d24` 判定（fe3c2 09:02:59）覆盖其 build 面，2 例测试（not.toHaveBeenCalled / 显式下发 2）在位 |
| 运行时风险 | ✅ **已封死**——未显式切换不下发，静默放大路径不存在 |
| 根治（缺口 1/2：ProviderDto + `ownerUserId`/`myRelation`/`visibility`） | ⏳ **Open**——已裁定并入批 4（与模型标签同批一次 export_ts）；批 4 落地后 QA 复核关闭 |

## TC-FE2/TC-PV 之外的核对

- 入库计划版本注记：`docs/qa/` 在库版 v1.9（P1 时点），QA 侧最新 v2.1——随下一 docs 窗口入库（v2.1 含 FE2/FE3/项目域全部增量格）；
- git 纪律：7 笔提交显式路径、无署名、禁入项与 `data/`/`adk-agent.db` 未触碰 ✓；
- 隔离硬性标准：九管理页 + 侧栏链路全查询 `(teamId,…)` 签名（FE2 11 + FE3 15 方法）结构性落地 ✓。

## 观察项（备注级）

1. `shell_standing` 并行偶发（本轮单跑复核绿，根治在 A 稳定性包排期）；
2. TC-PV-02 可达性缺口（myRelation 契约批 4 落地后销）；
3. 引导测试两处位置偏差（沿 P1 报告登记）；
4. goals 面板挂起（owner 设计前端形态后按存档设计节捡起，届时增补 TC）。

## 遗留风险（呈 owner 排期；承接 P1 报告 7 项 + 新增）

P1 报告 7 项继续有效（MySQL/PG、桌面 E2E、files 反查、租户改名/停用、perm 层级、unused deps、people 面板——**其中 people 面板已由 FE2 UserSelector 部分销账**，余 6 项）；新增：grants 共享 UI 的完整消费面（ProvidersPage 已覆盖 provider 域，skills/mcp 域共享管理入口未建——后端端点就绪）。

## 结论

**Pass。** 终验四门实质全绿（唯一红为既知偶发、预案判定 + QA 独立背书复核证据）、TC-PJ/TC-PV/TC-FE2 增量判定全部通过、隔离硬性标准结构性落地、QA-DEF-P2-01 处置合规（运行时风险已封死、根治有排期有归属）。**建议 PM 宣布 P2 Phase Accepted**——附条件：QA-DEF-P2-01 根治与缺口 1/2 三字段随批 4 关闭（已裁定，进批 4 验收门）；A 稳定性包排期建议随 P2 结论一并呈 owner。
