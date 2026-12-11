# 审批等待语义：不超时、挂起等决定（F4 架构文档）

审批/ask 等待项**没有超时**：等待项一直存活到用户做出决定（允许/拒绝/回答），
期间 run 以挂起（held）收尾、前端交互卡持续显示等待态。本文是唯一的集中说明
——各代码点注释引用此处，不再各自展开。

> 历史变更：旧实现有"双层超时自动拒绝"（桥轮询 120s Deny + 等待表 TTL 15min
> 写 Deny），与 adk-rust 框架语义（spec 3.3 §7.3）和产品预期（"一直等到客户
> 确认"）相悖，已整体移除。真机缺陷：用户 15 分钟后点"允许执行"全部 4101
> （寻址键已失效——TTL 已自动拒绝清行），审批形同虚设。

## 语义总览

| 维度 | 语义 | 代码点 |
|---|---|---|
| 等待期限 | **无**——等到用户决定为止 | 全链路无 TTL / 无自动 Deny |
| run 形态 | 确认未决时 run 以挂起收尾（`run_interrupted`，原因"等待审批确认"），不阻塞不超时 | `tools::hold_or_take_decision`（shell/ask 工具内确认）；框架 `record_held_call`（governed path） |
| 框架确认等待 | `AdkConfirmationBridge::decide` 轮询 `take_decision` 直到决定到达——**无内建 deadline、绝不自动 Deny**。框架侧 `RunConfig::tool_confirmation_timeout` 到点 drop 等待 future，且在 `approval_store` 在场 + `deny_on_confirmation_timeout=false`（默认）时把调用转 **held**（spec 3.3 §7.3） | `tools/src/approval.rs`；`agent/src/service.rs` RunConfig 装配 |
| 决定消费 | 用户回填写决定（CAS）→ 工具恢复轮 `take_decision` 取走**即消费删行** | `approval/src/lib.rs` |
| 生命周期清理 | run 收尾只清**本 run** 的未决幽灵行（兄弟等待项不动）；显式 `cancel_pending`（已决保护）；会话删除 | `agent/src/service.rs` `clear_pending_approvals` |
| 容量上限 | 512/租户（超限拒绝新登记，防内存放大——无 TTL 后的唯一无界增长防线） | `approval/src/lib.rs` `WAITING_CAP` |

## 时序（attended 与无人值守两形态）

### attended 主链（用户在场会话）

```text
t0        工具触发确认 → 等待表登记 + SSE approval_requested + 交互卡等待态
t0+       run 以挂起收尾（不超时、不自动拒绝）——等待项持久存活
t0+X      用户 REST approve / ask-answer 回填（X 任意长）
            → 决定落库（CAS）+ SSE/transcript approval_resolved 终态
              （前端交互卡立即落定已允许/已拒绝/已回答——刷新不回退）
            → 前端发 resume run → 框架 RESUME HELD CALLS 重派挂起调用
            → 工具重入 take_decision 取走决定（取走即删行）→ 执行/拒绝
```

### 无人值守停靠轮（goal worker）

同链路，无超时：停靠登记后 checkpoint `AwaitingApproval` 一直等人工 wake /
用户回填；回填成功经原生 apply / `wake_session_parked` 唤醒停靠轮恢复消费。

## 权威依据（adk-rust 3.0 框架）

`adk_core::governance::resolve_confirmation`：handler 未在
`tool_confirmation_timeout` 内决定时——

- run **有** `approval_store` 且未设 `deny_on_confirmation_timeout`
  （默认 false）→ `Resolution::Undecided` → `record_held_call` → 调用 **held**，
  run 以等待收尾（spec 3.3 §7.3："Nothing is decided by silence where a later
  decision can be read back"）；
- run **无** `approval_store` 或显式 `deny_on_confirmation_timeout=true`
  → 才 Deny（`handler_timeout`）。

本项目 attended RunConfig 恒装 `approval_store`（`store.native_service()`），
故框架原生语义就是"超时转挂起、绝不自动拒绝"——桥与等待表对齐它即可。

## 回填与复活防线（真机缺陷链）

旧实现"点允许 → 刷新 → 又是审批按钮"是三个缺陷叠加，均已修：

1. **取走不清行**：`take_decision` 旧实现只把 `decision_json` 清回 NULL（行
   保留为"未决"）——已消费的行以未决形态再次出现在收件箱，前端恢复再点亮
   按钮。现：取走即条件 DELETE（`WHERE decision_json IS NOT NULL`，二次 None
   幂等）。
2. **收件箱列已决行**：`inbox_by_session` 窄面合并旧实现不看决定位——已回填
   未消费的行仍被列为等待项。现：只列 `decision_json IS NULL` 的未决行。
3. **终态不可见**：decide 成功不写 `approval_resolved` 终态（SSE + 落库行），
   回放侧 `kind_name` 还把该 kind 翻成 "unknown"——刷新后卡片回退"等待审批"
   误导态。现：decide 成功即发终态（outcome=approved/denied/answered），
   `kind_name` 补映射，前端按 outcome 落定。

另有**兄弟互杀**缺陷：run 收尾清场旧实现清整会话等待行——两个待审批中批掉
第一个，其 resume run 收尾把第二个还在等的行也取消（第二个永远 4101）。现：
清场收窄到本 run 的行（`run_id` 匹配或本 run 生命周期内创建），且带已决保护
（已回填未消费的行留给 `take_decision`，早到回填不丢 C2③）。

## 参数出处速查

| 参数 | 值 | 出处 |
|---|---|---|
| 桥轮询间隔 | 50ms | `tools/src/approval.rs` `AdkConfirmationBridge::new` |
| 框架确认等待窗（内联等多久再挂起） | 生产 120s / 测试 30s | `agent/src/service.rs` `RunConfig::tool_confirmation_timeout`（= AgentDeps `approval_timeout`） |
| 等待表容量上限 | 512/租户 | `approval/src/lib.rs` `WAITING_CAP`（超限拒绝新登记，防内存放大） |

`tool_confirmation_timeout` 只是"run 内联等多久再转挂起"的窗口——到点后调用
转 held、等待项继续存活到用户决定，**不是**拒绝期限。
