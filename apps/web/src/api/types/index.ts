// ts-rs 生成物汇总入口：与 crates/wire/bindings 保持一致（复制产物，勿手改类型定义）。
// 业务代码统一从 '@/api/types' 导入 wire 类型。
export type { AskAnswerRequest } from './AskAnswerRequest';
export type { CapabilityReport } from './CapabilityReport';
export type { ContextBreakdownItem } from './ContextBreakdownItem';
export type { Envelope } from './Envelope';
export type { ErrorEnvelope } from './ErrorEnvelope';
export type { EventDto } from './EventDto';
export type { GoalSnapshot } from './GoalSnapshot';
export type { ModelCapabilities } from './ModelCapabilities';
export type { ModelDto } from './ModelDto';
export type { Page } from './Page';
export type { PairingCode } from './PairingCode';
export type { SessionDto } from './SessionDto';
export type { SessionSettings } from './SessionSettings';
export type { SubagentSnapshot } from './SubagentSnapshot';
export type { SseEvent } from './SseEvent';
export type { TokenPair } from './TokenPair';
export type { UploadAck } from './UploadAck';
export type { JsonValue } from './serde_json/JsonValue';
// 组织与权限域（Task 4.2 wire DTO 生成物）
export type { AccountDto } from './AccountDto';
export type { GrantDto } from './GrantDto';
export type { GrantEntry } from './GrantEntry';
export type { MeDto } from './MeDto';
export type { MeTeam } from './MeTeam';
export type { MeTenant } from './MeTenant';
export type { MeUser } from './MeUser';
export type { MemberDto } from './MemberDto';
export type { PermItemDto } from './PermItemDto';
export type { ResourceGrantBody } from './ResourceGrantBody';
export type { RoleDto } from './RoleDto';
export type { TeamDto } from './TeamDto';
export type { TenantDto } from './TenantDto';
export type { VisibilityBody } from './VisibilityBody';
