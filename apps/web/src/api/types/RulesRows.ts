/**
 * 规则页行（shell-rules / approval-rules——后端手拼 json 非生成物，前端手写对齐）。
 * Shell 规则 action 语义（db-entities 定稿）：0 拒绝 / 1 询问 / 2 允许。
 * 审批规则 scope：0 用户级 / 1 会话级。
 */
export type ShellRuleRow = { id: string, priority: number, pattern: string, action: number, enabled: boolean, };
export type ApprovalRuleRow = { id: string, scope: number, tool: string | null, prefix: string | null, enabled: boolean, };
