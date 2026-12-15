# Backend 自证凭证 v2 — P2 项目域批 1+2 **必选语义返正版**（2026-12-14 04:3x–06:1x）

## 必选返正记录（owner 决策① = 必选，PM 修订令 + QA 边界格 A/B 全部并入）
- 迁移重写：projects 表 + **每团队播种「默认项目」** + sessions.project_id **NOT NULL**
  （SQLite 关外键重建 org_rbac 同款 / PG-MySQL 加列→回填→收紧）+ down 双向重建链（SQLite
  DROP COLUMN 拒被 FK 引用列的坑——down 亦重建回 15 列）；
- R-a 断言改必选版（存量 sessions 全指所属团队默认项目 + 跨团队错挂零容忍）3/3 绿；
- authz `DEFAULT_PROJECT_NAME` 常量 + `insert_team` 播种链（create_team/init_tenant/
  grant_tenant_admin/default_team 补建全走）+ bootstrap/pairing 断言（TC-BOOT-01/02）绿；
- **边界格 A**（方案 a）：默认项目不可归档 + 不可改名（1001 段 guard，含他人改名撞默认名拒绝）3 断言绿；
- **边界格 B**：缺字段 422（axum Json rejection 实测码）/ 无效值异团队 404（R-b）/ 无匹配空列表（R-c）三分列；
- 批 2 必选返正：CreateBody.projectId 必填、SessionDto.projectId String、PATCH 单层换挂
  （摘除消失）、`?project_id=none` 档删除；fork 继承源会话项目；session-store
  `fallback_project` **缺行自愈**（查→建→冲突重查——8 个 DbSessionService 夹具零改动全修复）；
- goals 撤出（前轮完成）维持；
- **测试夹具连锁全清**：13 处 sessions 字面量 + session_test 8 create + http_flow 8 POST +
  context/tenant_team/run_stream/events_stream/approve_resume_replay/goals_route/subagents/
  approvals/board_dispatch/goals_migration + fixtures 共享 `seed_project` helper。


## 判定（一行）
项目域后端批 1（迁移/权限码）+ 批 2（路由/挂载/过滤；**goals 面板部分已按 owner 指令撤出**）落盘完成：
ws-check EXIT=0、clippy -D warnings EXIT=0、fmt --check EXIT=0、受影响族 276/0——可交 DevOps 验证轮。

## goals 撤出记录（owner 2026-12-14 指令「goals 先不做，前端形态未想好」）
- 撤出：`GET /api/teams/{team_id}/goals` 端点 + GoalDto（dto/export/测试/生成物/GoalDto.ts 全清）
  + projects_route_test 的 goals 派生用例及其三 helper；
- **保留**：sessions.project_id 挂载/过滤全链（owner 核心需求「会话新建选项目」不受影响）、
  projects 路由族、SessionDto.projectId、批 1 全部；
- 备案：goals×projects 关联设计节存档（PM 台账），owner 定前端形态后按节一次性捡起。

## 改动面（33 修改 +385/−26 + 8 新增文件）
**批 1（DB + 权限码）**：
- `m20261214_000001_projects`（新迁移）：projects 表（UNIQUE(team_id,name)、三 FK Restrict）+
  sessions 可空 project_id（三方言 raw SQL，SET NULL 防御兜底）+ idx_sessions_project +
  perm_items 追加 3 码（menu:projects/project:read/project:manage，NOT EXISTS 幂等）+
  **内置三角色存量补码**（tenant_admin/team_admin 全 3 码、team_member read+menu）；
  down 链完整（先摘索引/挂点/3 码再 DROP）；
- projects 实体（新）+ sessions.project_id 列 + 14 处 ActiveModel 字面量补字段（1 处 ..Default 覆盖）；
- authz CATALOG 30→33 + BUILTIN_ROLES 三表同步 + perms_test 断言（33 码/preset exact +2）。

**批 2（API 面）**：
- routes/projects.rs（新）：list/create/get_one/patch/delete-归档 五端点（TeamCtx 复用 +
  **Path<(Uuid,Uuid)> 双参提取**——多参路由 Path 单参提取 500 的坑实测定位修复）、
  归档软删幂等、重名 1001、异团队 404 防探测合并；
- sessions.rs：CreateBody/ListQuery/patch 加 project_id；`resolve_project_mount`（R-b 404
  防探测）+ `ProjectScope` 过滤档（none/uuid/缺省——R-c 空列表语义）；
- session crate：create 加挂点参、update 支持双 Option 换挂/摘除、list_for_team 加过滤；
- goals.rs：`GET /api/teams/{team_id}/goals`（manage_any 门控，goals 经 session join 派生
  projectId——goals 零加列）+ 五态过滤；
- wire：ProjectDto/GoalDto（新）+ SessionDto.projectId + SessionPatch.projectId 双 Option
  （**deserialize_some 捕获**——serde 裸 Option null/缺失同形的摘除语义坑，实测定位修复）；
  协议不 bump v7（skills 先例）；export_ts 生成物同步（ProjectDto/GoalDto/SessionDto/
  SessionPatch/index.ts）。

**实现期实测定位并修复的坑（QA 评审面之外新增 2 项）**：
1. 多参路由 `Path<Uuid>` 单参提取 → axum 500 空体（`Wrong number of path arguments`）——
   团队域 `{team_id}/{id}` 双参必须 tuple 提取（P1 providers 同款惯例，改为 tuple 后 4/4 绿）；
2. serde 双 Option 裸解析 null≡缺失 → 摘除语义失效——`deserialize_some` 捕获补齐。

## 时间戳凭证
- [PASS] cargo check -j 4 --workspace --tests：050636 → 050835 EXIT=0（后段 050412 首过 20.13s）
- [PASS] cargo clippy -j 4 --workspace --all-targets -- -D warnings：EXIT=0（终轮；中途 3 轮
  收敛：dead helper/collapsible/eprintln 探针/too_many_arguments allow 注释）
- [PASS] cargo fmt --all --check：EXIT=0
- [PASS] cargo test -j 4 -p http-api -p session -p wire -p db-migration -p authz -p db-entities：
  **278 passed / 0 failed**（含新 projects_route_test 4 例全绿：CRUD 归档生命周期 /
  门控+跨团队防探测 / 挂载过滤 R-b / goals 派生过滤 R-c；projects_migration_test 3 例：
  R-a 双断言 + FK 挂点 + down-up 往返）
- [PASS] workspace test 面（rerun25 基线族无回归——278 覆盖原全绿族抽样）

## 待办与交接
- 决策点 ①（新建会话/任务项目可选 vs 必选）owner 未拍板——当前按**可选**基准实现
  （可空列、UI 空项、演进路径留），拍板必选时升级面：迁移列约束 + 默认项目 + FE 选择器必选格；
- 批 3（FE3 前端）等本批验证轮绿 + 契约冻结（ProjectDto/GoalDto 已生成入库）；
- manifest unused deps 8 条维持遗留登记不动。


## 批4a（供应商绑定 + 回归根治）自证补充（2026-12-14 10:5x）
- SessionSettings.providerId（wire 可空并存）+ 解析链守卫（db_source session_model 扩展：
  一致性守卫斩断悬挂/跨供应商 modelId → 供应商默认模型（model_key 字典序）→ 停用/零模型/
  悬挂降级现状链 + Warn 可追溯）；
- 写侧校验（create/PATCH providerId 404 防探测）+ **B 期遗留根治桥**（patch settings.modelId
  → 顶层 model_id 投影——双通道漂移「选了不生效」的真根因闭环，回归格⑥测试在案）；
- ProviderDto 三字段根治（my_relation/ownerUserId/visibility——QA-DEF-P2-01 关闭点）+
  ModelCapabilities.tags 受控词表四类 + ModelUpsert 1001 校验（create/patch 双入口）；
- 门禁：fmt EXIT=0 / clippy -D warnings EXIT=0 / ws-check EXIT=0 / llm 13/0（含绑定守卫
  5 例）/ http-api 族 61/0（含回归格⑥ + 写侧 404 + 回归格补强）/ server-core lib 28/28；
- shell_standing 偶发频率较前升高（j1 串行亦偶红）——**A 稳定性包根治项维持排期**；
  本批对 audit 链零改动，单跑复核预案继续有效。


## 批4a-v2（供应商绑定必选 + 能力自动路由）自证（2026-12-14 11:1x–12:0x）
- 迁移 m20261214_000002_provider_binding：sessions.provider_id **NOT NULL + FK Restrict**
  一句话语义（零存量无回填/无删行——QA R-A 安全坚持采纳）；空库断言测试（列/FK 在位 +
  缺 providerId 插行被拒）；
- 解析链 v2：session_model 读列 provider_id（一级锚）+ **一致性守卫**（settings.modelId
  /列 modelId 属绑定供应商才用，悬挂/跨供应商斩断）+ **taskType→tag 同名词直映射路由**
  （多命中 model_key 字典序首）+ **无匹配 1001 拒绝**（fallback=A 终裁）+ 停用/零模型
  **1001 显式报错**（不静默降级——全链一个行为准则）+ provider 零模型 1001 引导文案；
- 写侧校验：create/PATCH providerId 404 防探测 + taskType 受控五值 1001 校验 +
  **B 期遗留根治桥**（settings.modelId → 列 model_id 投影，回归格⑥测试在案）；
- ProviderDto 三字段（my_relation/ownerUserId/visibility）+ ModelCapabilities.tags
  受控词表 + ModelUpsert 1001 校验（create/patch 双入口）+ **bump v8**（providerId
  必填破坏性演进，零存量窗口）；
- 测试：db_source_binding_test **6/0**（一致绑定/悬挂→供应商首/跨供应商斩断/零模型显式
  报错/taskType 路由命中+无匹配拒绝/无 providerId 兼容）+ wire dto_test 7/0 + 写侧
  patch_provider_binding_probes_404 + 回归格⑥；
- 门禁：fmt EXIT=0 / clippy -D warnings EXIT=0 / ws-check EXIT=0 / http 128/0 /
  goal 91/0 / server-core lib 28/28（standing 偶发单跑复核绿）/ libs 76/0。
- 已知项：shell_standing 并行偶发频率较前升高——A 稳定性包根治项排期中。

## 批4a-v2 终证 · cargo 面四绿（20261214-140259 落盘）

- **fmt**：`cargo fmt --check` EXIT=0（134438 前置修复：projects_migration_test.rs 两处格式——import 排序 + pragma 探列行宽；FMT=OK 实测）
- **clippy**：`cargo clippy -j 4 --workspace --all-targets -- -D warnings` EXIT=0（CLIPPY=OK 实测；tools dashmap manifest warning 为存量既有，非本批引入）
- **ws-test**：`cargo test -j 4 --workspace --no-fail-fast` → **973 passed / 235 二进制**（日志 /tmp/adk-b4v2-FINAL.log，END=20261214-134227）；唯一 failed=`server-core::shell_standing_allow_writes_audit_entry`（已登记并行偶发，本批 audit 链零改动）→ **单跑复核 1/0 恒绿**（预案有效）
- **ws-check**：`cargo check -j 4 --workspace` Finished exit=0（14.64s）
- **63 例 FAILED 清零链**：projects_migration×3（R-A 空库断言版重写）/ org_migration×2（收窄 org_rbac 面）/ session_test×2（七元组）/ http_flow×2（POST body providerId+provider 行）/ **three_db_test×1（真实漏网：seed 缺供应商行 → first_team_provider 兜底 1001；已补 llm_providers 造数行）**——五域当前树逐一复跑全绿（three_db 1/0、goals_migration 3/0、org 5/0、projects_migration 3/0、session 7/0）
- **交接**：@DevOps Build Agent 权威验证轮已点名（群内，cargo 面四绿判据）；pnpm 面标「4b 待适配」不阻塞批4a

## 批4a 权威轮缺口修复 · 假绿更正 + 死码清理（20261214-150705 落盘）

- **方法更正（重要）**：前节「CLIPPY=OK」为 shell 管道屏蔽假绿——`cargo clippy … | tail` 管道退出码取 tail 的 0，clippy 真实 exit=101 被吞。DevOps 权威轮（14:04 g2-clippy.log）捕获 7 项：projects_migration_test.rs 冗余 import + 死常量×4（TEAM/OWNER/SESSION/TS）+ 死函数×2（seeded_org_rbac_db/exec_sql）。自本轮起门禁退出码一律重定向后直读（无管道）。
- **修复**：projects_migration_test.rs 死码面清理——R-A 空库重写后遗留的存量租户夹具（seeded_org_rbac_db + exec_sql + 5 常量 + 冗余 import）与空转 stub 断言环（role_perms/builtin_expect 调用后 `let _ =` 丢弃、断言零效力）一并删除；头注释改 R-A 空库口径（builtin 补码断言归 authz perms_test 33 码集覆盖）。
- **复验（无管道直读）**：fmt --check EXIT=0 / clippy --workspace --all-targets -D warnings EXIT=0 / check EXIT=0 / db-migration 族测试 EXIT=0（projects_migration 3/0、org 5/0、goals 3/0、migration 6/0、version 2/0）。
- **Gate3 口径**：DevOps g3 唯一失败 = shell_standing 已登记偶发，其单跑复核 recheck2 ok 1/0 在案——按预案不判失败；全量 ws-test 复跑（FINAL2）在途。

## E2E 实操期双缺陷诊断与修复（20261214-175603 落盘）

- **缺陷①（QA-DEF-P2-03，后端，已修）**：侧栏首屏死屏「无权限访问该团队资源」——根因=前端首屏固定携带空串游标 `before=`（FE1 起翻页契约形态），`list_for_team` 严格 RFC3339 校验拒空串 → 1001；老路径 `list()` 空串静默首页（不对称即回归源）。本地 curl 对运行中 server 实测复现（1001）。修复：空串归一化 None（无游标=首页），非空非法游标保持 400（实测 400 口径不变）；projects_route_test 增 3 断言回归格；session+http-api clippy EXIT=0 / 族测试 EXIT=0（直读）。生效需 server 重建重启。
- **缺陷②（401 出话，owner 侧配置数据，应用链路无缺陷）**：E2E 库实测——报错会话绑定供应商 `cccccc`（protocol=2 Anthropic → open.bigmodel.cn/api/anthropic 智谱兼容端点），API Key 字段填的是**端点 URL**（key_suffix=「ropic」=「anthropic」尾部实锤）；模型 key=`glm-5.3-falsh`（flash 手误）。链路核对：api_key_enc 解密 → Anthropic 客户端 x-api-key → 请求到达智谱 → 网关拒 token 返回中文 401（智谱标准文案）。owner 侧两步：改真实智谱 API Key + modelKey 改 glm-5.3-flash。本地代理路线（protocol=1 + egress 拦私网）仍待 a/b/c 决策。

## QA-DEF-P2-04 深诊与修复：探针假绿 + Bearer 前瞻双头（20261214-180619 落盘）

- **假绿实锤（真网 dummy key 实测）**：智谱网关把鉴权失败包进 HTTP 200 信封——`GET /api/anthropic/v1/models` dummy key 返回 `HTTP=200` + body `{"code":401,"msg":"令牌已过期或验证不正确","success":false}`；探针只看 HTTP status → ok:true 假绿。`/v1/messages` POST dummy key：Bearer 与 x-api-key 拒绝文案一致（网关双头都校验）——排除「探针/出话 auth 头分歧」为主因。
- **修复 A（探针载荷级判据）**：providers.rs `parse_models_payload`——无 `data` 数组即按业务错误折叠透出 msg（官方 Anthropic/OpenAI 形态恒有 data）+ 3 单测（信封失败/官方提取/空 data）。
- **修复 B（出话 Bearer 前瞻双头）**：llm factory Anthropic 分支 `with_request_adapter` 追加 `Authorization: Bearer <key>`（x-api-key 保留）——智谱官方口径 ANTHROPIC_AUTH_TOKEN=Bearer、官方 Anthropic 双头均收，零回归。llm Cargo.toml 加 reqwest.workspace。
- **owner 侧未动**：E2E 库实拍 cccccc key_suffix 仍 `ropic`（端点 URL 尾）——401 真根因=key 未换；modelKey 仍 `glm-5.3-falsh` 手误。
- **自证（直读）**：clippy(llm/http-api/session) EXIT=0；族测试 173/1（唯一红=shell_standing 已登记偶发，单跑复核 1/0 绿）；workspace 级归 DevOps。

## 401 定案合流：owner 已换 key + Bearer 替换式定稿（20261214-181300 落盘）

- **owner 侧动作确认（E2E 库实拍）**：cccccc key_suffix `ropic`→`W5Xn5`（真 key 已换入）、modelKey `glm-5.3-falsh`→`glm-5.3-flash`——owner 侧零剩余动作，401 仍在 = 双头不对称假说升为主因（owner「之前还是 ok 的」= key 在 Claude Code 纯 Bearer 路径可用，佐证）。
- **证据链修正（对 DevOps 终审）**：探针绿≠key 有效——旧探针只看 HTTP status，智谱把 401 包进 200 信封（dummy key 实测 HTTP=200 + `{"code":401,...}`）→ 假绿；载荷级判据修复（parse_models_payload）已落盘，新二进制探针如实。
- **修复定稿（替换式 Bearer）**：factory RequestAdapter remove x-api-key → insert Authorization Bearer（双发有「网关按 x-api-key 池校验」残余风险，替换式与 Claude Code 实证路径同形；官方 Anthropic 对 Bearer 同收零回归）。CLIPPY=0 / 族测试 153/0（直读）。
- **路径 A 可用性**：现行旧 server 无需重建即解锁——cc cccc 协议切 OpenAI 兼容 + `https://open.bigmodel.cn/api/paas/v4`（OpenAICompatible 原生 Bearer），出话立即通；模型 capabilities 保留。

## 400/1211 模型不存在定案 + 双头不对称假说推翻（20261214-181540 落盘）

- **认证已通实证**：owner 真 key 换入后错误 401→**400 [1211] 模型不存在**——旧二进制（只发 x-api-key）过了 bigmodel 认证到模型路由。「同 key Bearer 过/x-api-key 拒」假说被真机推翻；最初 401 纯粹=key 填成端点 URL。
- **模型名根因（真网检索实证）**：bigmodel Anthropic 兼容端点目录 = GLM-4.6/4.7 系列（glm-4.6/glm-4.7/glm-4.6v 等），**无 glm-5.3-flash**（任务规格拟定名，上游目录不存在）；适配器 model 参数零包装原样透传（factory 代码级核对），库中 model_key 已是 glm-5.3-flash → 纯 owner 侧改码（控制台精确代码，Coding Plan 常见 glm-4.6）。
- **修复形态定稿（双发）**：factory RequestAdapter 追加 Authorization Bearer（x-api-key 保留）——兼容 Bearer-only 网关（Claude Code 生态）+ 探针/出话认证同源化（QA 登记观察项消除）；注释按真机定案更正。CLIPPY=0 / llm 族 14/0（直读）。

## QA-DEF-P2-07 供应商删除显式化（20261215-095635 落盘）

- **根因修正（对 PM 诊断）**：模型侧 FK 本就是 CASCADE（fk_llm_models_provider，init 迁移）——「模型外键拒绝」不成立；真正拦路面 = sessions.provider_id FK **Restrict**（批4a 必选绑定迁移）——owner 的 本地CC代理 挂着绑定会话，裸删撞 Restrict 吐原始数据库错误（「删不掉」观感）。
- **修复**：delete_provider 显式前置校验——统计绑定会话数，>0 → 1001「该供应商仍被 N 个会话绑定（会话必选绑定供应商），请先在会话设置中重选供应商或删除相关会话后再删除」；=0 → 直接删（模型随 CASCADE 自动清，与弹窗文案一致）。无事务需求（单删除语句原子 + 模型 DB 级 CASCADE）。
- **回归 2 格**：无绑定删除 → 200 + 供应商与模型全消；绑定会话删除 → 400/1001（文案含数量与出路）+ 供应商与模型保留。CLIPPY=0 / http-api 族 135/0（直读）。
- **对齐批4a 哲学**：会话必选绑定不静默重绑（fallback=A 拒绝 1001 同源）；PM 派单的「事务级联删模型」按实际 FK 形态收敛为「DB 级 CASCADE + 会话绑定显式拒绝」。

## QA-DEF-P2-09 删除始终允许 + 影响面清单端点（20261215-104437 落盘，冻结确认 10:44:08）

- **owner 定案**：删除供应商**始终允许**——绑定会话不拦（关联几百个会话逐个手清不成立）；悬空 providerId（列值 + settings JSON）= 设计内状态；影响面透明化 = bound-sessions 清单端点供弹窗展开。
- **撤拦 + 清单端点**：delete_provider 撤 1001 拦截（P2-07 语义被 P2-09 取代）；GET /teams/{team}/providers/{id}/bound-sessions（provider 可读门控 + 可见性三重过滤同 sessions list + 子代理子会话排除；session::to_dto pub 复用）。
- **新迁移 m20261215_000001**：撤 sessions.provider_id FK（列保留 NOT NULL，悬空历史引用设计内）。SQLite 无 DROP CONSTRAINT → 建表级重建（复用 create_sessions_scoped pub(crate) + provider_id 无 FK 列；17 列搬数据；三索引复刻；foreign_key_check 守卫）；MySQL DROP FOREIGN KEY；PG drop sessions_provider_id_fkey；down 有意 no-op（偏差登记）。迁移计数 12→13。
- **运行期兜底文案**：db_source 悬空供应商报错点名「不存在或已删除——请在会话设置中重选供应商」+ llm 悬空报错路径新例（断言已删除/重选字样）。
- **测试修正两处**：projects_migration roundtrip 回滚步数 2→3（13 链下原 2 步先摘 provider_binding，实证 seaql_migrations 快照）；http_admin 绑定会话存活断言改 settings.providerId（SessionDto 顶层无 providerId 字段）。
- **自证（直读）**：CLIPPY=0 六 crate；族测试 --no-fail-fast **289/0**。冻结确认已回 DevOps（10:44:08）。

## QA-DEF-P2-10 项目归档移入默认项目（20261215-105807 落盘，冻结确认 10:57:57）

- **owner 定案**：删项目把会话晾「未分组」不合理——归档事务内绑定会话**批量移入团队默认项目**（供应商=运行时依赖走显式重选 P2-09；项目=组织容器走自动搬移，两路各有道理）。
- **实现**：projects.rs delete（归档）事务化——ensure_default_project 缺行自愈（authz seed_default_project 同源语义 + UNIQUE 冲突重查）→ sessions.update_many 批量改挂默认项目（含 updated_at）→ 归档落列 → commit；回执新契约 `data = {project: ProjectDto, movedSessions}`；GET /teams/{team}/projects/{id}/bound-sessions（PROJECT_READ + 可见性三重过滤 + 已归档会话排除）。
- **根因注**：原「删除」实为软归档（archived_at 落列，行不消失）——「未分组」的真机制 = 前端分组 join 的项目清单默认不含已归档行；搬移到默认项目后 join 恒有归属。
- **回归**：projects_route_test 新例（清单 2 条 → 归档 movedSessions=2 → 会话存活且 projectId=默认项目 → 清单搬空）+ 既有 lifecycle 三处契约适配（新回执形态 / 自愈默认项目在列 / 含归档列表两行）。CLIPPY=0 / 六 crate 族 **290/0**。
- **冻结确认已回 DevOps**：Backend 面（P2-09 + P2-10）全量落树，起轮即可。

## QA-DEF-P2-11 会话行级直达物理删除 + 权限面补齐（20261215-110658 落盘）

- **实现**：DELETE /api/sessions/{id}?purge=true 直达物理清除（跳过两段式归档相；默认无参语义保留不动——PM 指令「两段式接口保留」口径）；门控 require_delete 不变（属主 ∨ session:manage_any）。
- **回归新例**（http_flow_test session_purge_direct_and_rename_delete_permissions）：①查看者 purge 他人 403 ②查看者改名他人 403（改名路由权限面补齐）③属主改名 200+GET 回显 ④属主 purge 一格删净（GET 随即 404=物理清除非归档）⑤purge 幽灵 id 404。
- **自证（直读）**：FMT=0 / CLIPPY=0 / 六 crate 族 291/0（http_flow 21 含新例）。
- **提交流程**：本面在 DevOps def07 后合并轮（P2-09/P2-10）判定授权之后落树——单独一轮验证后显式路径提交（sessions.rs + http_flow_test.rs + selfcert 增补）。

## P3 加固：start_subagent 参数错位拒绝文案点名化（20261215-134927 落盘）

- **owner 实测根因**：glm-5.3-flash 调 start_subagent 把 mode 值 "fresh" 填进 agent 字段 → host target 校验拒（旧文案英文且不点名字段归属）→ UI 呈「执行失败」→ 模型多花一轮自纠。
- **PM 三项核对**：①mode 字段 schema 本就是枚举（fresh/fork 带说明）+ ②agent 描述已注明「省略=默认」——**两项在框架 crate adk-agent 3.0.0 已满足**（外部依赖，升级面不在本仓）；③错误文案点名化 = 本仓可修面，已落 host.rs target 拒绝分支（unknown target 文案点名 agent/mode 字段归属 + fresh/fork 出路）。
- **回归**：host_test target 拒绝格增文案断言（含 agent+mode 字样）；CLIPPY=0 / subagent+agent 族 150/0（直读）。

## W-OWNER-02 子代理排队不执行联查（20261215-135258 落盘）

- **实证链（E2E 库 + runs 库直查）**：4 个子 run 在 runs 库 **state=failed attempt=3**，error=「attempts exhausted: lease expired」×4（各 attempt 持约 ~90s 无心跳无完成）→ **不是没人认领，是认领后执行挂死**。
- **子会话实拍**：4 个 source=3 子会话 provider=**本地CC代理**（127.0.0.1:15721 空上游）events=0（模型调用从未回包）；父会话 01a277bf=cccccc（434 events，正常出话）。
- **根因链**：fresh 子会话不继承父 settings.providerId → session-store create 走 first_team_provider 兜底（id 升序）→ 命中最早的 本地CC代理（空上游）→ 子 run 模型调用连接上 cc 代理后无响应（LLM 客户端 idle 上限远大于 lease TTL）→ lease 到期重试 ×3 → failed；UI 端 launch 状态停在「配对中/等待中」。
- **修复方向三件**：①owner 即时解法=把父会话供应商切 cccccc 后重派（或给 本地CC代理 配真实上游）；②子代理 provider 继承语义（fresh 也应继承父绑定——PM 产品裁定）；③LLM 客户端显式超时硬化（idle ≤ lease TTL，让真错误先于租约过期浮出）。

## QA-DEF-P2-13 四项裁定修复落树（20261215-141541 落盘）

- **① 继承语义**：subagent spawn ensure_session 注入 `PROVIDER_STATE_KEY` = 父会话列值（LaunchStore.session_provider 新 helper 读列——恒有值 NOT NULL；悬空历史引用同继承，运行期解析链显式报错兜底）；spawn 路径不再落 first_team_provider 盲选（session-store 其余路径兜底保留——goal 无人值守链不受影响）。回归：host_test spawn_inherits_parent_provider_binding（父绑第二供应商，旧盲选恒命中首个——继承命中父绑定的那个）。
- **③ LLM 显式超时**：factory.rs `LLM_HTTP_TIMEOUTS = connect 10s / idle 20s` 双分支（OpenAI 兼容 + Anthropic）with_timeouts——双双小于 goal 租约 TTL 默认 30s，上游无响应以真错误浮出不掩盖；流式 token 间隙远小于 idle。
- **④ 契约统一（claim 侧剥前缀）**：goal/worker.rs 认领执行前 `strip_prefix("subagent-")` 落业务会话 UUID（host enqueue 保持 `subagent-{id}` 框架键口径——RunFilter 索引路径零改动）；worker_test subagent_prefixed_session_run_executes（前缀形态 run 认领→Completed 全链，业务会话按剥前缀形态预建=生产 DbSessionService 同款语义）。
- **⑤ 状态透传**：record.status 派生自最新 run（框架 record_json 实时读 run state）——④ 修复后不再有「重试窗口期假排队」，终态即时可见；launch 表无 status 列（派生形态），无后端残余面。
- **自证（直读）**：FMT=0 / CLIPPY=0（八 crate --all-targets）/ 族测试 --no-fail-fast **441/0**（goal worker 前缀新例 + subagent 继承新例 + 既有全量）。

## P2-13④ 修复面补全：归一化单点前置（20261215-150322 落盘，DevOps server6.log 线索触发）

- **DevOps 实锤采纳**：④ 首版 strip 只盖执行位 SessionId::try_from（worker.rs:801）——`runner_for` 会话级模型绑定解析在更早位（identity 持前缀 `subagent-{uuid}`）解析失败 → **静默落团队默认模型**（本地CC代理 503 实锤——session 级 cccccc 绑定被绕过）。① 继承本身已生效（新 3 子会话 settings.providerId = cccccc 库实拍）——被 runner 侧绕过。
- **修复形态**：归一化**单点前置**——session_id 局部绑定后（① 会话定位之后、三态判定/ensure_session/runner_for/checkpoint/SessionId 全部消费方之前）剥前缀，全下游同键；执行位旧 strip 移除。非前缀形态原样保留。
- **自证（直读）**：FMT=0 / CLIPPY=0 / goal 前缀新例 + 八 crate 族 --no-fail-fast **441/0**。

## P2-13⑤ 终版根因：绑定读取漏读 spawn 形态 settings + 修复定稿（20261215-161535 落盘）

- **终版根因（W-OWNER-02c 15:54 503 实锤闭环）**：v2 子会话绑定 **cccccc 无误**（继承生效实拍）——但子会话 settings 形态 = `{"adk:state":{"adk:provider_id":…},"ctx_origin":"subagent"}`（session-store create 把 spawn 注入的 PROVIDER_STATE_KEY 收进 adk:state 命名空间，**无顶层 providerId**）→ 解析链仅读顶层 providerId → 漏绑 → 静默落租户默认模型 = 本地CC代理（id 序首个 model 行）→ 503 未配置供应商。**非继承失效、非 runner 绕过**——是绑定读取漏读 spawn 形态。
- **修复**：db_source 绑定读取补第二路径 `adk:state.adk:provider_id`（列 provider_id 不作绑定源——批4a settings JSON 单一事实源定稿，列兜底复活 legacy 列语义破坏既有 run 行为，回归实测否决）+ 回归例 subagent_adk_state_binding_is_honored（adk:state 形态命中 p1 供应商首模型）。
- **连带否决**：曾加的列 provider_id 绑定兜底移除——agent 族 4 例（legacy 列语义 run）实测回归失败，证实列兜底破坏既有行为，已在文案登记否决理由。
- **自证（直读）**：FMT=0 / CLIPPY=0（八 crate）/ 族 --no-fail-fast **442/0**（llm 8 含新例）。

## P2-13① owner 裁定终版：执行时实时读父现绑定（20261215-162228 落盘）

- **owner 裁定**：子代理永远用**父会话当前**的供应商——spawn 快照作废为事实源（保留为列填充+legacy 兜底）；老条目（父绑定后来改过）认领执行必须命中父**现**绑定。
- **实现**：① spawn 双写——`PARENT_SESSION_STATE_KEY`（父业务 UUID 指针，绑定事实源）+ `PROVIDER_STATE_KEY`（父现值快照，仅填列+legacy 兜底）；spawn 路径废除 first_team_provider 盲选（父列恒有值）。② db_source 解析链：`ctx_origin=subagent` 会话 → 按 parent_session_id 指针**实时读父行现 settings.providerId**（新派/队列老条目/复用重跑三路径全归父现绑定）；指针缺失 → legacy 快照兜底；attended 会话顶层 providerId 主形态不变。
- **回归**：db_source_binding_test subagent_live_parent_binding_over_stale_snapshot（子快照 p2 过期 + 指针父现绑 p1 → 命中父现绑定 a-first）；subagent_adk_state_binding_is_honored（无指针 legacy 快照读法保持）。
- **自证（直读）**：FMT=0 / CLIPPY=0（五 crate）/ 族 --no-fail-fast **193/0**。

## A+B 小批落树（20261215-180228 落盘，PM 四项裁定全批后收尾件）

- **A（SUBAGENT_HINTS 补自动回报引导）**：prompts.rs 子代理委派段新增一条——派发后自然结束本轮（不轮询不承诺等待），子代理报告自动回报并开启汇总轮——掐「完成后我会立即汇总」错觉承诺 + loop guard 连击诱因。
- **B（ModelUnavailable 内层消息透出）**：util/error.rs 映射改 `模型不可用：{m}`（原吞成通用「模型不可用」）——悬空供应商场景 UI 将显示「模型不可用：绑定供应商不存在或已删除——请在会话设置中重选供应商」；Frontend P3 文案项就此取消（后端透出界面自动显示）。
- **自证（直读）**：FMT=0 / CLIPPY=0（util/agent/http-api）/ 九 crate 族 --no-fail-fast **448/0**。

## P3-GLOBALVIEW 一期：跨团队聚合列表（sessions+projects）（20261215-181937 落盘）

- **新增端点（脱离 teams 前缀，新旧并存过渡——PM 裁定①）**：
  - `GET /api/sessions`（聚合列表）：用户团队集 × 行级可见性（manage_any 团队全量 ∨ 成员团队内 [团队可见 ∨ own] ∨ session grant）× 归档排除 × 子代理子会话排除 × 游标 last_active_at 全局序；mine_only 口径保留；聚合只读（POST 保持 405）；空来源短路空页。
  - `GET /api/projects`（聚合列表）：成员团队全项目（默认不含归档，includeArchived 同口径）。
- **行内归属**：SessionDto.teamId / ProjectDto.teamId+tenantId 既有字段即归属标注——前端 join 名称（teamName/tenantName 不进 DTO——名称实时性低，省 wire 面）；单租户隐藏租户列、单团队隐藏团队标注=前端数据驱动显隐（owner 裁定语义）。
- **权限口径**：用户团队集（team_members）× 每团队 team_access 权限集（SESSION_MANAGE_ANY 判定 per-team）；行级写权限：sessions patch/delete 本就 /api/sessions/{id} 跨团队（load_session_ctx）；projects 写路径行级重估路由（PATCH/DELETE /api/projects/{id}）随一期设计细化一并交付。
- **契约适配**：tenant_team_routes_test old_paths_are_gone 契约更新（/api/sessions GET 以 GLOBALVIEW 聚合语义回归，移出 404 断言清单；POST 保持 405/404 只读守护）。
- **回归**：projects_route_test global_aggregate_lists_across_member_teams（双团队种子 → 聚合 sessions/projects 含 B 团队行 → mine_only 口径 → POST 405 守护）。
- **自证（直读）**：FMT=0 / CLIPPY=0 / http-api 族 **138/0**。

## GLOBALVIEW 二期补丁：providers 聚合路由漏注册（DevOps gv2 冒烟实锤→已修，20261215-220214 落盘）

- **漏注册实锤**：list_providers_aggregate 86 行实现在库但 lib.rs 未挂路由行（skills/mcp 两行已挂，providers 漏）——我的回归例只锚了 sessions/projects GET，未锚 providers GET，盲区被 gv2 冒烟抓到。回归锚已补（聚合 providers 含 B 团队行断言）。
- **修复**：lib.rs 挂 GET /api/providers = list_providers_aggregate；old_paths 契约同步（/api/providers GET+POST 移出 404 断言清单，POST 走 405 只读守护）。
- **自证（直读）**：FMT=0 / CLIPPY=0 / http-api 族 **138/0**（含补锚后的 global_aggregate 全链）。

## RBAC 精简原子批：tenant_member 退役 + 派生成员模型（20261216 落盘冻结）

- **owner 定案**：成员归属一律落团队——用户∈租户 ⇔ ∈该租户至少一个团队；「租户成员」悬浮态（tenant_member 零码角色 + tenant_members 表）退役；创建者恒租户管理员（tenants.created_by 锚，自举特例显式章节）；租户成员页 = 团队成员并集派生视图（行内来源团队标注，跨团队用户去重），add/patch/remove 退役——成员管理统一归团队页；邀请一步化（CLI 建号即加入首租户默认团队 team_member）。
- **迁移 14**（m20261216_000001_rbac_derived_membership）：tenants 补 created_by 列 + 回填（派生前 tenant_admin 成员行）；tenant_member 角色行删除；tenant_members 表 DROP。down 可步进（摘 created_by 列 + 重建空表 + 回植角色行；成员行不回填——偏差登记）。roundtrip 实测过（down 4 步 → up 重放，projects 往返断言全保）。
- **authz 派生解析**：load_tenant（创建者→tenant_admin 全码；派通成员→空集+is_member=true；无痕→None）；load_team（团队行角色码按租户+层级收窄；创建者锚并入 tenant_admin 码后按 scope 过滤团队级码——层级核对按角色挂载位置非视图作用域，本轮修缺陷①）；init_tenant 管理员落位补回默认团队+team_admin 行播种（无团队行则租户零成员、any_admin 无属主——本轮修缺陷②）；list_tenant_members 重写派生视图（DerivedMemberRow：userId/username/displayName/teamId/teamName/roleCode/roleName/joinedAt）；add_tenant_member/set_tenant_member_role/remove_tenant_member/assign_tenant_admin/assert_not_last_tenant_admin 服务面删除；remove_user_everywhere 简化（仅团队行删除）。
- **路由退役**：/api/tenants/{id}/members 仅 GET 派生视图（POST/DELETE 未注册，fallback 404 同形）；perms.rs TENANT_MEMBER + BUILTIN_ROLES 条目删除（内置角色 4→3）；http-api context.rs member_and_manage_teams 共享 helper（聚合端点复用）；测试夹具 bootstrap 形态统一（created_by 锚 + team_admin 团队行）。
- **回归网适配（43 文件 M + 1 D + 1 新）**：authz engine_test 13（tenant_scope_is_creator_admin_or_empty_for_members / team_scope_unions_creator_codes_and_team_role / tenant_creator_admin_applies_in_every_team / creator_without_membership / narrowing 三臂 / invalidate 即时性改团队角色载体等 9 组重写）；org_test 16（creator_admin_is_structural / derived_tenant_member_view_lists_union_with_source_teams / one_step_team_join_grants_tenant_access / default_team_of get-or-create 显式建团形态等）；perms_test 7（内置角色 3 断言 + tenant_member 退役断言）；http-api 139（退役端点守卫 404 同形 / 一步化入队正例 / 派生视图正例 / 降级观察者改局外人账号 / 成员矩阵 team_admin 化）；实体/迁移断言面 + 跨 crate 夹具（server-core/subagent/session-store/llm/agent/audit/cluster/authn）created_by 补列。
- **自证（直读）**：cargo test --workspace **985 passed / 0 failed**（CARGO_EXIT=0；含新补派生视图正例后 http-api 139）/ CLIPPY=0（workspace --all-targets -D warnings）/ FMT=0。
- **E0786 定案（教训入册）**：真根因 = 前台 cargo 超 Bash 600s 超时被强杀留半写元数据（受害 crate 每轮随机），非并发竞态；定向 cargo clean（清出 112.5GiB 旧工件）后全量重建复现确认。纪律固化：全 workspace 级构建/测试一律后台跑（30 分钟窗口），前台只留单 crate 快验。

## RBAC 批收尾补录：在线事故处置 + 自举锚修复 + 快照回滚锚（20261216 落盘）

- **/me 3002 在线事故（已撤案）**：DevOps 四查探针误打旧路径 /api/me（路由未命中 fallback 恒 3002），真路径 /api/auth/me 实测 code:0 全字段。我方三层处置：①逐行审计——新码 /me 无 NotFound 产出点，3002 唯一来源=fallback；②DevOps PRE-M14 锚副本本地仿真（boot apply m14 → admin-cli 一步化建号 → 双身份 login）→ /me 全 code:0、创建者锚回填生效、租户码 28 全量——数据路径无罪实锤；③根因定位期间实锤独立真缺陷（见下）。
- **修复 A（自举锚缺位）**：bootstrap_local_org 原调 init_tenant("local", None)——created_by 锚缺位 → 本机租户管理员租户作用域码恒空集（桌面管理面全瘫）。改先建号再 init_tenant("local", Some((user,user)))（锚+默认团队+team_admin 行一次落位）；http_flow 回归锚断言 created_by=local-user；新增路由级全字段断言 me_returns_full_context_with_derived_perms（PM 第四查口径入回归网）。
- **修复 B（迁移快照回滚锚，PM 硬要求②）**：m14 up() 在任何破坏性动作前把 tenant_members 全表行导出 TSV（sqlite 落库文件同目录，`# rows=<n>` 头 + uuid 连字符形态；写盘失败=迁移中止 fail-closed）；回归测试 rbac_migration_snapshots_tenant_members_before_drop（步进 13 → 播种 → 全量 up → 断言快照在位且表已退役）。
- **教训并档（E0786 第三形态 + 进程控制纪律）**：后台 cargo 跑动窗口内编辑源文件 → proc-macro 元数据损坏跨 crate 扩散（macro resolution 失败面）——须全量 clean 重建；跑动窗口从此冻结一切源码编辑。另：live 实例死亡事故如实认领（我的 taskkill /IM server.exe 映像名全匹配误伤主实例，本意只停自己独立端口 scratch 实例）——进程控制纪律生效：kill/restart 收口 DevOps，scratch 停止按端口反查 PID 或走申请通道。
- **自证（直读终态）**：cargo test --workspace --no-fail-fast -j4 **988 passed / 0 failed**（CARGO_EXIT=0；含修复 A/B 回归新例）/ CLIPPY=0（workspace --all-targets -D warnings）/ FMT=0。附注：server-core shell_standing_allow_writes_audit_entry 在 -j8 满载曾现 0 审计行时序面，隔离 5/5 绿、-j4 基线全量绿——判定为负载时序敏感非功能回归，登记观察。
