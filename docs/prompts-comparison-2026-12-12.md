# 提示词对比分析：adk-agent × claude-code-system-prompts（2026-12-12）

对照样本：`D:/code/claude-code-system-prompts`（Claude Code v2.1.337 提取版，Piebald AI 维护）。
辅佐参照：cortex-agent（`base_instruction.md` 为本仓 BASE_INSTRUCTION 的上游蓝本）、codex（分层缓存思想）。
本文先给结论（差距/可借鉴/不适用），末节给逐项实施清单。

## 一、adk-agent 提示词全景（现状梳理）

| 层 | 位置 | 内容 | 现状评估 |
|---|---|---|---|
| 系统提示词 stable 前缀 | `crates/agent/src/prompts.rs` `BASE_INSTRUCTION` | 十段行为准则（Personality / Task Execution / Goal Fidelity / Responsiveness / Don't Waste Calls / Tool Discipline / Corrections / Exploratory Questions / Final Message / Completion Audit） | 骨架对齐 cortex-agent 裁剪版；相比 Claude Code 缺安全边界、全范围交付、代码纪律等段 |
| 系统提示词 volatile 段 | 同上 `TOOL_RESULT_PRESENTATION` / `SUBAGENT_HINTS` / `APPROVAL_*_HINT` / `environment_layer` | 工具卡呈现约束 / 委托纪律 / 无人值守审批双档 / OS+shell+cwd+runtimes | 质量高，不动 |
| 压缩体系 | `crates/agent/src/history_compactor.rs` `DEFAULT_PROMPT`、`COMPACT_SUMMARY_PREFIX` | no-tools guard + 6 段结构化摘要 + 回注四句护栏 | 对齐 Claude Code 压缩体系蓝本，不动 |
| code 五件套描述 | `crates/builtin-tools/src/code.rs` | read/write/edit/glob/grep 各一句话 | **过薄**：无使用契约（何时用/边界/与其他工具协同） |
| shell 描述 | `crates/builtin-tools/src/shell.rs` | 沙箱+审批+web_fetch 路由 2 行 | 缺专用工具优先路由清单与超时语义 |
| ask_user 描述 | `crates/builtin-tools/src/ask_user.rs` | 提问+questions 结构化入参 | 缺「何时该问」决策指引 |
| web_fetch 描述 | `crates/builtin-tools/src/web_fetch.rs` | 8 条行为契约 | 对齐 ZCode/CC 风格，不动 |
| todos 双工具描述 | `crates/builtin-tools/src/todos.rs` | 计划清单语义 | 对齐 harness §7.6，不动 |
| get_context_remaining | `crates/builtin-tools/src/context.rs` | measured/estimated 双口径 | 真实计量口径（真机踩雷已修），不动 |
| 浏览器工具勘误装饰 | `crates/server-core/src/lib.rs` `BROWSER_DESC_OVERRIDES/NOTES` | 描述对真行为校准 | 真机审查 2026-12-11 刚收口，不动 |
| board 工具描述 | `crates/board/src/tools.rs` | 逐字对齐参照实现 | 不动 |
| 前端资源 | `apps/web` | 仅 usage 展示，无提示词内容 | 无需处理 |

硬约束：`context_breakdown.rs` 的 `TOOL_SECTION_HEADS` 按 `## Don't Waste Calls`、
`## Tool Discipline` 两个标题在 BASE_INSTRUCTION 内切段计入前端 tool_prompt 桶——
改造时这两个标题必须原样保留。

## 二、Claude Code 主提示词的组织方式（对照样本）

Claude Code 不存在单一提示词字符串，而是 500+ 段条件拼装。与本次改造相关的核心块：

- 身份行：`You are an agent working with the user toward their goals, using your own judgment along the way.`（collaborative-goals 变体）
- **Harness 段**（system-prompt-harness-instructions，324 tks）：输出介质（终端 markdown）、权限模式语义（denied=用户拒绝，调整而非原样重试）、hook 反馈当作用户反馈、独立调用并行、`file_path:line_number` 可点击引用。
- **Doing tasks 系列**：软件工程语境（104 tks）/ 不加戏（73 tks）/ 编码安全 OWASP（67 tks）/ 无兼容 hack（52 tks）/ 无不必要错误处理（64 tks）/ ambitious tasks（47 tks）。
- **沟通**：Communication style（297 tks，用户看不到工具调用/关键时刻简短更新/结束总结一两句/注释默认不写）、Act when ready（68 tks）、Exploratory questions（75 tks）、Emoji avoidance（31 tks）、Correction restraint（365 tks）。
- **安全**：Action safety and truthful reporting（161 tks）、Executing actions with care（1105 tks）、Check in before costly work（253 tks）、Censoring assistance with malicious activities（98 tks）。
- **交付**：Delivering work at full scope（605 tks）、Finish the request instead of stopping early（785 tks）。
- 工具描述：每个内建工具带 Usage 段（Read/Edit/Write/Glob/Grep/Bash 各 100~400 tks），含先读后改、覆盖语义、专用工具路由、破坏性 git 操作规避等行为契约。

## 三、差距点（CC 有、本仓缺、值得吸收）

| # | 差距 | CC 依据 | 吸收理由 |
|---|---|---|---|
| G1 | 难逆/外发动作先确认；一次批准不跨上下文；删除/覆盖前先看目标；如实报告结果 | action-safety-and-truthful-reporting | 本仓只有机审三层裁决，模型侧行为准则空白；弱模型（GLM 等）尤其需要 |
| G2 | 全范围交付：不悄悄缩水、歧义按谨慎同事解读、阻塞时完成其余部分并在最终消息开头报告 | delivering-work-at-full-scope + finish-the-request | 现有 Goal Fidelity 只讲「不缩小目标」，缺操作细节 |
| G3 | 完成请求不早停：回合持续到做完、任务大小不是先请示的理由 | finish-the-request | Task Execution 只有 keep going 一句 |
| G4 | 代码纪律：注释 why-only、不写计划文档、不加戏、编码安全 | comment-why-only + no-unnecessary-additions + doing-tasks-security | 本仓面向编码场景但全部缺失 |
| G5 | 权限拒绝语义：denied=用户拒绝，调整而非原样重试 | harness 段 | shell 审批拒绝是真实高频路径，模型重试被拒命令浪费轮次 |
| G6 | 独立工具调用并行 | harness 段 | 读多文件场景省轮次 |
| G7 | 代码引用 `file_path:line_number` | tone-and-style-code-references | web 前端代码引用锚可点击，格式统一 |
| G8 | 关键时刻简短更新（发现/转向/阻塞） | communication-style | 现有 Responsiveness 只有「工具调用前 preamble」 |
| G9 | emoji 回避 | emoji-avoidance | 一句话成本，聊天面板场景通用 |
| G10 | 工具描述使用契约：先读后改、覆盖语义、恰命中一次、limit 截断、专用工具路由 | Edit/Write/Grep/Bash 工具描述 | 五件套一句话太薄，模型只能靠试错学习边界 |

## 四、可借鉴点（本仓已有近似，精修）

- **Task Execution 尾句**已有 Act when ready 思想（「有足够信息就行动，不重推已定事实」），与 CC 原文几乎同句——保留。
- **Corrections** 是 CC Correction restraint 的精简版——保留。
- **Exploratory Questions** 比 CC 版多「recommendation + tradeoff」硬约束——保留。
- **Responsiveness** preamble 机制与 CC 「首工具调用前一句话说明」同源——补「关键时刻更新」即可。
- **Final Message** ≤10 行约束比 CC 的「一两句总结」更宽，符合聊天面板产品形态——保留行数口径，补「改了什么+下一步」骨架与代码引用格式。

## 五、明确不适用的点（不吸收）

| CC 段 | 不吸收理由 |
|---|---|
| ARTIFACT marker 机制 | 本仓未实现该机制（既有测试锁定 BASE_INSTRUCTION 不得出现 ARTIFACT，防幻觉行为） |
| Output Style / Learning mode / Plan mode / Focus mode 全部条件段 | 本产品无这些模式开关 |
| Chrome in Chrome / Artifact / Cowork / Slack / Memory / Dream / Fork / Workflow 段 | 工具面不存在，照抄即诱导幻觉调用 |
| Read 工具 `cat -n` 行号前缀剥离说明 | 本仓 read_file 是纯行文本、无行号前缀，照抄即失真 |
| Glob「sorted by modification time」 | 本实现按 glob 遍历顺序返回——声明面必须对真行为校准（本仓铁律），不写排序 |
| Bash 沙箱证据段、毫秒超时体系 | 本仓 shell 是秒制 timeout_sec + 沙箱桥，机制不同 |
| Censoring assistance 完整段 | 面向蒸馏小模型的策略复读；本仓走厂商对齐模型，且审批/沙箱机械护栏已存在。仅以一句授权边界语吸收进安全段 |
| 环境段时间层 | 既有裁剪决策已登记（无 per-request 通道且易击穿缓存前缀） |

## 六、实施清单（逐项）

1. **`crates/agent/src/prompts.rs` — BASE_INSTRUCTION 扩充**（保持 10 段骨架与两节工具纪律标题）：
   - Personality：+emoji 回避一句（G9）。
   - Task Execution：+完成请求不早停细节（回合持续到做完、任务大小不是请示理由、阻塞时完成其余）（G3）。
   - 新增 `## Delivering Work`：不悄悄缩水、歧义按谨慎同事解读、中途不确定先做不依赖答案的部分（G2）。
   - 新增 `## Safety And Honesty`：难逆/外发先确认、批准不跨上下文、删除/覆盖前看目标、如实报告、破坏性 git 操作想更安全替代、授权安全测试边界（G1）。
   - Responsiveness：+关键时刻简短更新（G8）。
   - Tool Discipline：+denied 调整不重试（G5）、+独立调用并行（G6）。
   - 新增 `## Code Discipline`：注释 why-only、不写未经要求的计划文档、不加戏、编码安全（G4）。
   - Final Message：+`file_path:line_number` 引用格式（G7）、+「改了什么+下一步」骨架。
   - 同步更新测试锚点：段落锚点数组、字符预算锚点（2600→约 4300，上限 4000 放宽至 5200，注释说明吸收依据）。
2. **`crates/builtin-tools/src/code.rs` — 五件套描述扩充**（对真行为校准）：read_file 行范围与输出预算、write_file 覆盖语义+优先 edit_file、edit_file 恰命中一次+读后改、glob_files 模式示例+limit 截断、grep_files 正则+glob 过滤+limit 截断（G10）。
3. **`crates/builtin-tools/src/shell.rs` — 描述补充**：专用工具优先路由清单（cat→read_file 等）、超时默认 60s、cwd 相对工作区根（G10）。
4. **`crates/builtin-tools/src/ask_user.rs` — 决策指引**：只在答案改变下一步行动时才问（CC AskUserQuestion decision guidance）。
5. **测试**：`prompts.rs` 内部测试锚点更新；`context_breakdown` 依赖的两节标题不动，其测试无需改动；全量 `cargo test` 保持绿。

## 七、验证

- `cargo test -p agent -p builtin-tools`：提示词锚点/守恒式/工具行为测试全绿。
- 全量 `cargo test`：无回归。
- 每个独立改动单独提交（提交信息中文、仓库现有风格）。
