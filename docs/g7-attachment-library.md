# G7 附件/产物库实施登记（item 316 / item 323）

> 权威设计：`E:/worker-targets/attachment-library-design/design.md`（主设计书）+
> `E:/worker-targets/attachment-library-design/addendum-owner-decisions.md`（owner 2027-01-01
> 拍板后修订补充，凡冲突以补充为准）。本文只登记**实施期结论**，不重复设计正文。

## B-10 `session_attachment_refs` 关联表评估结论（本轮不落表）

评估全文见补充设计 §1.9（候选方案 / 收益-代价矩阵 / 结论 / 触发条件）。落地要点：

- **结论**：G2 注锚泛化（非图 `InlineData` 注 `annotations` + `session_ids_of_row` 扫描面
  `MESSAGE ∪ STEER`）之后，S1 协作臂 Arm C 的候选集在生产 mime 事实（`sniff_mime` 值域不含
  `text/*`、`NormalizeConfig::default()` 无 `TextExtractor` → 非图上传全部走 `InlineData`）下
  与 G6 放行面完全对齐；本轮**不新建** `session_attachment_refs` 表、不在 `load_attachments`
  写引用行。
- **触发再评估条件**（满足任一即按 B-10 另立项）：
  1. `session:manage_any` 团队管理员场景 S1 P95 延迟超 SLO（建议观测 p95 > 300ms 或查询数 > 3s）；
  2. 未来注入 `TextExtractor` 使某 mime 走 `Part::Text`（无 `annotations` 载体），或出现
     外置文本附件（>64KB）协作读需求；
  3. owner 要求「上传行精确来源会话」（多会话引用溯源）。
- **未来立项范围**：新迁移（`(tenant_id, session_id, attachment_id, created_at)` +
  `UNIQUE(session_id, attachment_id)`）、`routes/run.rs::load_attachments` 授权成功后幂等写入
  （并强校验 `attachment.tenant_id == session.tenant_id`）、S1 Arm C / S2 候选改走索引连接；
  若把 refs 并入 G6 授权面属**授权扩展**，须另开安全评审 S-6。

## G2 注锚泛化边界登记（维持不做/不覆盖）

- 存量旧行（无 `annotations` 锚）**不回填**：旧非图/旧 steer 附件协作者读维持 403；被新
  run/steer 再次引用即获锚。
- `>64KB` 外置文本行（text 列清空）`session_ids_of_row` 预筛不命中（图片同样，既有边界）。
- 未来 `TextExtractor` → `Part::Text` 无 `annotations` 字段，协作者不覆盖（见上 B-10 触发条件 2）。
- 非图 `InlineData` 锚**不设 `uri`**（adk-model OpenAI 两套 convert 用 `uri` 末段当 PDF 文件名）
  ——红线，单测（`agent::native_kernel::executor::g2_anchor_tests` / `native_kernel_steer_multimodal_test`）
  锁定 `uri == None`。
