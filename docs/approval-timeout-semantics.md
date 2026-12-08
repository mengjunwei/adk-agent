# 审批超时双层语义（F4 架构文档）

审批/ask 等待项的超时语义由**两层互补机制**承载：桥内轮询超时（秒级、run 内实时）
与等待表 TTL 扫描（分钟级、跨 run 兜底）。本文是唯一的集中说明——各代码点注释
引用此处，不再各自展开。

## 双层总览

| 层 | 代码点 | 时限 | 作用域 | 超时动作 |
|---|---|---|---|---|
| L1 桥轮询超时 | `tools::AdkConfirmationBridge`（`tools/src/approval.rs`） | `approval_timeout`（生产装配 120s，`server-core` AgentDeps 装配段；测试替身 30s） | **run 内**：桥在 `ToolConfirmationHandler::decide` 的轮询循环里等待 | 取 `Deny` 返回（工具立即收到拒绝，模型侧自动继续）+ `cancel_pending` 清等待表行 |
| L2 等待表 TTL 扫描 | `approval::ApprovalGateImpl::expire_due_rows`（`approval/src/lib.rs`，`WAITING_TTL_SECS = 15min`） + 装配周期任务 `spawn_approval_expiry_scan`（`server-core`，60s 扫描周期） | 15 分钟（TTL）+ 至多 60s（扫描粒度，最坏延迟 TTL+60s） | **跨 run**：重启后仍有效的持久等待表（`approval_pending` 表） | 域层写 `Deny` 决定（CAS，行保留为已决）→ 三路送达：SSE `ApprovalResolved{outcome:"timeout"}` / transcript 落 `approval_resolved` 行 / goal 停靠轮 wake |

另有一道静默兜底：`expire_stale_rows`（写入期惰性回收）——每次 `record_pending`
首步把超 TTL 的**未决**行物理删行（已决保护：`decision_json IS NULL` 才删）。
它与 L2 条件重叠无害：L2 先行的行已决（惰性回收天然跳过）、L2 未扫到的行被惰性
回收（防幽灵条目滞留）。即 `tools` 桥注释所称"桥超时自带 cancel 与 run 收尾清场
之外的第三道兜底"。

## 时序（attended 与无人值守两形态）

### attended 主链（用户在场会话）

```text
t0    工具触发确认 → 桥 record_pending 登记 + SSE approval_requested
t0+   桥在 decide 轮询循环等待（50ms 间隔点查 take_decision）
t0+X  用户 REST approve 回填（X < 120s）
        → 桥轮询取走决定 → 工具继续执行（正常路径）
t0+120s  无回填
        → L1：桥超时 Deny + cancel_pending——run 内立即收尾，不等 L2
```

### 无人值守停靠轮（goal worker）

无人值守轮的工具确认不进桥轮询循环——run 以挂起收尾、checkpoint
`AwaitingApproval` 停靠（pause 档等人工 wake / wait 档 `not_before` 到期自然恢复）。
L1 对停靠轮无对象，超时全靠 L2：

```text
t0    停靠登记（等待表行 + checkpoint）
t0+15min±60s
      L2 扫描命中：域层写 Deny 决定（行保留——恢复轮 take_decision 消费面）
        → ① SSE ApprovalResolved{timeout}（前端交互卡落超时终态）
        → ② transcript approval_resolved 行（回放侧同源，刷新不回退等待态）
        → ③ wake_session_parked（决定已写，停靠轮恢复后自动消费 Deny 继续）
```

ask_user 同链路：L1 超时 Deny（run 内）与 L2 超时写 Deny（停靠/重启残留）语义
均为"等待回答超时，已自动继续"（reason 文案区分 ask 与审批，见
`expire_due_rows`）。

## 互补关系与边界

- **L1 管"在途等待"**：桥轮询循环只在 run 存活期间存在——run 结束（取消/中断/
  关停放弃）循环即消亡，L1 不再有任何作用。此时等待表行由 run 收尾
  `cancel_pending` 或 L2 兜底清理。
- **L2 管"持久残留"**：等待表落库（重启恢复面），桥轮询循环消亡后遗留的未决行
  只有 L2 能送达超时终态。没有 L2，挂起的交互卡会永远呈"等待审批"误导态、
  goal 停靠轮永不自动恢复。
- **优先级**：任一层先命中即写 Deny（同一 CAS 键 `function_call_id`，行级原子
  防重复消费）——另一层后续命中看到已决行自然跳过（L2 的 CAS false 分支 /
  L1 的 `take_decision` 取走后 None）。两层并发命中不产生双重 Deny。
- **时限关系**：L1（120s）≪ L2（15min）。在途等待 2 分钟即失败返回，不让模型
  干等；持久残留给 15 分钟人工窗口（refresh 后仍可回填），过期才自动拒绝。

## 参数出处速查

| 参数 | 值 | 出处 |
|---|---|---|
| 桥轮询间隔 | 50ms | `tools/src/approval.rs` `AdkConfirmationBridge::new` |
| L1 超时（生产） | 120s | `server-core/src/lib.rs` AgentDeps `approval_timeout` |
| L1 超时（测试替身） | 30s | `http-api/src/test_support.rs` / `agent` 测试 |
| 等待表 TTL | 15min | `approval/src/lib.rs` `WAITING_TTL_SECS` |
| L2 扫描周期 | 60s | `server-core/src/lib.rs` `spawn_approval_expiry_scan` |
| 等待表容量上限 | 512/租户 | `approval/src/lib.rs` `WAITING_CAP`（超限拒绝新登记，防内存放大） |
