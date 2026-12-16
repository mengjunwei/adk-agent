/**
 * 审计日志行（audit feature 检索投影）：后端手拼 DTO（非 ts-rs 生成物），
 * 前端手写形状对齐；createdAt RFC3339 兼作 before 增量翻页游标（可往返解析）；detail 为 JsonValue（实测=对象 {status,trace_id}——渲染需 stringify）。
 * feature 未装配节点 GET 404（前端降级空态提示）。
 */
export type AuditLogRow = { id: string, createdAt: string, userId: string | null, operation: string, resourceType: string, resourceId: string | null, detail: unknown, ip: string, };
