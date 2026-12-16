/**
 * 目录搜索行（W-NEW-11：GET /api/tenants/{tid}/directory-users?q=&limit=——
 * 租户管理员可用的全平台用户目录搜索，供拉全局新账号入团队）。后端手拼 DTO
 * 前端手写对齐；disabled 停用号后端已过滤不出候选；q=username/displayName OR contains。
 */
export type DirectoryUserRow = { id: string, username: string | null, displayName: string, };
