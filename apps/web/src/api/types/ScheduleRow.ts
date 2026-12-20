/**
 * 定时任务行（schedules——后端手拼 json 非生成物，前端手写对齐）。
 * spec 三态：{kind:'cron',expr,timezone} | {kind:'at',at:RFC3339} | {kind:'every',period_secs}；
 * missedPolicy："skip" | "fire_once" | {catch_up:n}；id 为自由 String（非 UUID）。
 * teamId 为行内归宿（E 件归属标注 ①：经 targetSession join sessions.team_id 派生；
 * 幽灵 target/已删会话 → null）。
 */
export type ScheduleSpec = { kind: string, expr?: string, timezone?: string, at?: string, period_secs?: number, };
export type ScheduleRow = { id: string, spec: ScheduleSpec, missedPolicy: unknown, paused: boolean, nextFireAt: string | null, revision: number, targetSession: string, teamId: string | null, text: unknown, };
