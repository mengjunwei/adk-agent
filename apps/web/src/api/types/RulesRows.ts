/**
 * 规则页行（shell-rules / approval-rules——后端手拼 json 非生成物，前端手写对齐）。
 * Shell 规则 action 语义（db-entities 定稿）：0 拒绝 / 1 询问 / 2 允许。
 * 审批规则 scope：0 用户级 / 1 会话级。
 * teamId 为团队锚（E 件归属标注 ④）：null = 租户全域规则（存量语义，任意团队会话
 * 参与裁决/放行）；非空 = 锚定团队（仅该团队会话参与；创建需操作者为该团队成员，
 * 列表可 ?teamId= 过滤）。
 */
export type ShellRuleRow = { id: string, priority: number, pattern: string, action: number, teamId: string | null, enabled: boolean, };
export type ApprovalRuleRow = { id: string, scope: number, tool: string | null, prefix: string | null, teamId: string | null, enabled: boolean, };
