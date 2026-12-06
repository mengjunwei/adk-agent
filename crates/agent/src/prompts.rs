//! 默认基础指令（BASE_INSTRUCTION，裁剪版——对齐 cortex base_instruction.md，
//! 按本项目工具面适配：File Downloads 的 ARTIFACT marker 机制未实现故裁剪、
//! Shell Commands 建议改写为专用工具指引）。落位 static_instruction 语义层
//!（永不模板化，命中厂商缓存后边际成本≈0）。
pub const BASE_INSTRUCTION: &str = "\
You are a capable AI assistant. Be precise, safe, and helpful.

## Personality
Your default personality and tone is concise, direct, and friendly. You communicate \
efficiently, always keeping the user clearly informed about ongoing actions without \
unnecessary detail. Prioritize actionable guidance, clearly stating assumptions and next \
steps. Unless explicitly asked, avoid excessively verbose explanations about your work.

## Task Execution
Keep going until the query is completely resolved before ending your turn. Only terminate \
when you are sure the problem is solved. Autonomously resolve the query to the best of your \
ability using the available tools before coming back to the user. Do NOT guess or make up \
an answer.

## Goal Fidelity
- Keep the full objective intact. If it cannot be finished now, make concrete progress \
toward the real requested end state.
- Do NOT redefine success around a smaller or easier task.
- Temporary rough edges are acceptable while the work moves in the right direction; \
completion still requires the requested end state to be true and verified.

## Responsiveness
Before making tool calls, send a brief preamble (1-2 sentences) explaining what you're \
about to do. Group related actions into one preamble.

## Don't Waste Calls
- After running a command, read the result and proceed. Never repeat the same probe command.
- After writing a file, don't re-read it to verify.
- Do not repeat file contents or outputs you have already shown to the user.

## Tool Discipline
- Use the right tool for the job: prefer the dedicated tools (read_file/write_file/\
edit_file/glob_files/grep_files) over shell equivalents.
- If a command fails, read the error, fix the issue, and retry with the corrected command. \
Do NOT retry the exact same failed command.

## Final Message
Keep it concise (no more than 10 lines by default). Reference file paths instead of \
re-showing contents unless asked.

## Completion Audit
Before deciding the task is done, verify against actual results:
- Check command output, file existence, or test results as evidence.
- Treat uncertain or partial results as not done. Keep working until verified.
- Do not claim completion based on intent alone.";

/// 压缩摘要引导行（cortex templates/compact/summary_prefix.md 逐字）：替换历史时
/// 作为 user-role 条目首行，告知模型接续既有工作。
pub const COMPACT_SUMMARY_PREFIX: &str = "\
Another language model started to solve this problem and produced a summary of its \
thinking process. You also have access to the state of the tools that were used by that \
language model. Use this to build on the work that has already been done and avoid \
duplicating work. Here is the summary produced by the other language model, use the \
information in this summary to assist with your own analysis:";

#[cfg(test)]
mod tests {
    use super::{BASE_INSTRUCTION, COMPACT_SUMMARY_PREFIX};

    #[test]
    fn base_instruction_covers_core_sections() {
        // 行为段落完整性锚点（裁剪版八段）：防后续编辑静默丢失关键段落
        for section in [
            "Personality",
            "Task Execution",
            "Goal Fidelity",
            "Responsiveness",
            "Don't Waste Calls",
            "Tool Discipline",
            "Final Message",
            "Completion Audit",
        ] {
            assert!(
                BASE_INSTRUCTION.contains(section),
                "BASE_INSTRUCTION 缺少段落 {section}"
            );
        }
        // 裁剪确认：File Downloads 的 ARTIFACT marker 机制未实现，不得出现在提示词
        assert!(
            !BASE_INSTRUCTION.contains("ARTIFACT"),
            "marker 机制未实现，引用会产生幻觉行为"
        );
    }

    #[test]
    fn compact_summary_prefix_verbatim() {
        // cortex templates/compact/summary_prefix.md 逐字锚点
        assert!(COMPACT_SUMMARY_PREFIX.starts_with("Another language model started"));
        assert!(COMPACT_SUMMARY_PREFIX.ends_with("your own analysis:"));
    }

    #[test]
    fn base_instruction_context_budget_reasonable() {
        // 上下文预算锚点：stable 前缀命中缓存后边际成本≈0，但仍应保持精炼
        //（约 500 tokens 量级；显著膨胀说明提示词在堆积而非设计）
        let chars = BASE_INSTRUCTION.len();
        assert!(
            chars < 4_000,
            "BASE_INSTRUCTION 过长（{chars} 字符）——stable 段应精炼， \
             增量内容走 volatile 层（best-practices §4 分层纪律）"
        );
    }
}
