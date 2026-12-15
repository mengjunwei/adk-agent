/**
 * 派生成员行（RBAC 精简派生视图）：各团队成员并集 + 行内来源团队标注——
 * 一人多团队多行（每行=该用户在某团队内的归属与角色）。后端手拼 json
 * （非 ts-rs 生成物），前端手写形状对齐；add/patch/remove 已退役，
 * 成员管理统一归团队页。
 */
export type TenantMemberRow = { userId: string, username: string | null, displayName: string, teamId: string, teamName: string, roleCode: string, roleName: string, joinedAt: string, };
