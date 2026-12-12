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

## 三、差距点（CC 有、本仓缺、值得吸收——每项附基于本项目特性的取舍）

| # | 差距 | CC 依据 | 取舍理由（基于本项目特性） |
|---|---|---|---|
| G1 | 危险动作的安全语义与如实报告 | action-safety-and-truthful-reporting | **按本仓审批机制改写吸收，不搬 CC 原句**：CC 的 "confirm first" 是模型自主确认（CC 无自动审批卡）；本仓 shell/URL/动作类工具经三层裁决自动弹审批卡、run 挂起等决定，模型没有也不需要"先确认"的主动动作。模型侧真正缺的是三条纪律：不双问（系统会问，ask_user 预问是浪费一轮）、不绕过（被拒/待批动作不得用其他工具等效达成——shell 被拒后改用 write_file 写脚本绕行是真实风险面）、一次批准只覆盖原动作（与 COMPACT_SUMMARY_PREFIX 既有口径同源）。如实报告（测试失败带输出、跳过步骤明说）无对应机械护栏，纯靠提示词，全量吸收 |
| G2 | 全范围交付：不悄悄缩水、歧义按谨慎同事解读、阻塞时完成其余部分 | delivering-work-at-full-scope | 本仓 Goal Fidelity 只讲「不缩小目标」（goal 域无人值守视角），缺 attended 交互侧的操作纪律。"check in" 在本仓语境即 ask_user 工具（其描述面已有「答案改变下一步才问」决策指引），语义兼容、无机制冲突，吸收 |
| G3 | 完成请求不早停：回合持续到做完、任务大小不是先请示的理由 | finish-the-request | 本仓 runner 循环由模型持续驱动、LoopGuard 只拦冗余重复调用，不设步数上限——「keep working」语义与守卫机制正交不冲突；「任务大小不是请示理由」与本仓 ask_user 决策指引互补（一个防早停、一个防滥问），吸收 |
| G4 | 代码纪律：注释 why-only、不写计划文档、不加戏、编码安全 | comment-why-only + no-unnecessary-additions + doing-tasks-security | 本仓是编码主场景产品（code 五件套+shell）但全部缺失；纯模型行为纪律，与任何机制无冲突，吸收 |
| G5 | 权限拒绝语义：denied=用户拒绝，调整而非原样重试 | harness 段 | 本仓审批拒绝路径真实返回 denied 错误码（tool.browser_action.denied 等），模型侧此前无对应指引，重试被拒命令浪费轮次——正是本仓机制的行为补全，吸收 |
| G6 | 独立工具调用并行 | harness 框架段 | 本仓框架按工具并发安全标记调度（read/glob/grep 标 concurrency_safe），单响应多调用无论框架并行或顺序执行都省模型往返，语义安全，吸收 |
| G7 | 代码引用 `file_path:line_number` 格式 | tone-and-style-code-references | CC 的动机是终端可点击；本仓 web 前端**没有** file:line 点击交互——吸收为纯格式约定（帮用户定位），不宣称可点击；与前端工具卡路径锚展示风格一致，保留 |
| G8 | 关键时刻简短更新（发现/转向/阻塞） | communication-style | 本仓前端工具卡已承载工具细节（TOOL_RESULT_PRESENTATION 已禁正文倒灌），但「何时该发正文」此前只有 preamble 一条；关键时刻更新补全正文时机纪律，与工具卡呈现约束正交，吸收 |
| G9 | emoji 回避 | emoji-avoidance | 聊天面板场景通用礼仪，一句话成本，吸收 |
| G10 | 工具描述使用契约 | Edit/Write/Grep/Bash 工具描述 | **只借「写使用契约」的形式，内容全部对本仓真行为校准**：恰命中一次（hits!=1 报错不落盘）、limit 截断（200/100 默认值）、64K 输出预算（生产 governor=64*1024）、相对路径拒绝（resolve() 真行为）、超时 60s（unwrap_or(60)）；CC 与本仓实现不符的语义一律不搬（详见 §五） |

## 四、可借鉴点（本仓已有近似，精修——每条附保留/精修的项目特性依据）

- **Task Execution 尾句**已有 Act when ready 思想（「有足够信息就行动，不重推已定事实」），与 CC 原文几乎同句——保留：该语义与本仓 LoopGuard 正交（守卫拦冗余调用，此句管决策纪律），无需改写。
- **Corrections** 是 CC Correction restraint 的精简版——保留：本仓 stable 段精炼纪律（字符预算锚点）下，CC 全文 365 tks 的展开（含 thinking 块豁免等 CC 特有语境）不适合照搬，本仓模型无独立 thinking 通道豁免需求。
- **Exploratory Questions** 比 CC 版多「recommendation + tradeoff」硬约束——保留：本仓 attended 场景用户期待直接建议；CC 的「2-3 句/可转向」措辞是终端交互习惯，本仓聊天面板已有独立消息形态承载，不加。
- **Responsiveness** preamble 机制与 CC「首工具调用前一句话说明」同源——精修：补「关键时刻更新」三条时机（发现/转向/阻塞）；**不吸收** CC 的 "Assume users can't see most tool calls"（本仓前端工具卡对用户可见，正文重复工具细节由 TOOL_RESULT_PRESENTATION 单独管——两仓呈现介质不同）。
- **Final Message** ≤10 行约束比 CC 的「一两句总结」更宽，符合聊天面板产品形态（本仓消息气泡承载结构化总结，终端换行成本不存在）——保留行数口径，补「改了什么+下一步」骨架；`file_path:line_number` 以纯格式约定吸收（本仓前端无点击交互，不照抄 CC 的 clickable 动机）。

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

## 六、实施清单（逐项——借鉴全部按本项目特性改写，不照搬 CC 语义）

1. **`crates/agent/src/prompts.rs` — BASE_INSTRUCTION 扩充**（保持 10 段骨架与两节工具纪律标题）：
   - Personality：+emoji 回避一句（G9）。
   - Task Execution：+完成请求不早停细节（回合持续到做完、任务大小不是请示理由、阻塞时完成其余）（G3）。
   - 新增 `## Delivering Work`：不悄悄缩水、歧义按谨慎同事解读、中途不确定先做不依赖答案的部分（G2；"check in" 即本仓 ask_user 语义）。
   - 新增 `## Safety And Honesty`（G1，**按本仓审批机制改写**）：危险动作由审批流自理（系统挂起并问用户）→ 模型义务为不双问、不绕过（待批/被拒动作不得用其他工具等效达成）、一次批准只覆盖原动作；看目标/防破坏性捷径/如实报告/授权安全测试边界为通用纪律直吸收。CC 的 "confirm first unless durably authorized" **不搬**——本仓审批是系统行为不是模型行为，直搬会诱导 ask_user 预问造成双重确认。
   - Responsiveness：+关键时刻简短更新（G8）。
   - Tool Discipline：+denied 调整不重试（G5，对应本仓 denied 错误码真貌）、+独立调用并行（G6，对应框架并发安全标记）。
   - 新增 `## Code Discipline`：注释 why-only、不写未经要求的计划文档、不加戏、编码安全（G4）。
   - Final Message：+`file_path:line_number` 纯格式约定（G7，不宣称可点击——本仓前端无该交互）、+「改了什么+下一步」骨架。
   - 同步更新测试锚点：段落锚点数组、语义锚点（denied/并行/file:line/emoji）、字符预算锚点改为区间断言 [4800, 5400)（骤降防误删、骤增防堆积，双向护栏）。
2. **`crates/builtin-tools/src/code.rs` — 五件套描述扩充**（G10，全部对真行为校准）：read_file 相对路径约束+行范围闭区间+64K 输出预算、write_file 覆盖/新建+父目录自动创建+优先 edit_file、edit_file 恰命中一次（hits!=1 不落盘真行为）+读后改、glob_files 模式示例+limit 截断（默认 200）、grep_files 逐行正则+glob 过滤+limit 截断（默认 100）+截断非全量警示。
3. **`crates/builtin-tools/src/shell.rs` — 描述补充**：专用工具优先路由清单（本仓真实工具名 read_file/glob_files/grep_files/write_file/edit_file）、超时默认 60s（unwrap_or(60) 真行为）、cwd 默认工作区根。
4. **`crates/builtin-tools/src/ask_user.rs` — 决策指引**：只在答案改变下一步行动时才问（贴合本仓 ask_user=审批流入口的真貌，防把可自查决策推给用户浪费审批轮）。
5. **测试**：`prompts.rs` 内部测试锚点更新；`context_breakdown` 依赖的两节标题不动，其测试无需改动；全量 `cargo test` 保持绿。

## 七、验证

- `cargo test -p agent -p builtin-tools`：提示词锚点/守恒式/工具行为测试全绿。
- 全量 `cargo test`：无回归。
- 每个独立改动单独提交（提交信息中文、仓库现有风格）。
