// 附件库展示层纯函数（item 316 G7 F-3）：来源类型（origin）文案、类型（kind）
// 文案、协作可见判定、来源会话解析。origin/kind 值域与 wire AttachmentDto 同源
// （crates/wire/src/dto.rs：origin 0..4 / kind 1..3）。
import type { AttachmentDto } from '@/api/types';

/** origin 标签文案（Tag 用）：0 存量未知 → 其他；未知值兜底 其他。 */
export function originLabel(origin: number | null | undefined): string {
  switch (origin) {
    case 1:
      return '上传';
    case 2:
      return '视觉产物';
    case 3:
      return '工作区产物';
    case 4:
      return '框架产物';
    default:
      return '其他';
  }
}

/** kind 文案：1 图片 / 2 文档 / 3 文件；未知值兜底「未知」。 */
export function kindLabel(kind: number | null | undefined): string {
  switch (kind) {
    case 1:
      return '图片';
    case 2:
      return '文档';
    case 3:
      return '文件';
    default:
      return '未知';
  }
}

/** origin 筛选下拉选项（含「其他」= 存量未知 0）。 */
export const ORIGIN_FILTER_OPTIONS: { value: number; label: string }[] = [
  { value: 1, label: '我上传的' },
  { value: 2, label: '视觉产物' },
  { value: 3, label: '工作区产物' },
  { value: 4, label: '框架产物' },
  { value: 0, label: '其他' },
];

/** kind 筛选下拉选项。 */
export const KIND_FILTER_OPTIONS: { value: number; label: string }[] = [
  { value: 1, label: '图片' },
  { value: 2, label: '文档' },
  { value: 3, label: '文件' },
];

/**
 * 协作可见判定（addendum §1.5）：库页 S1 含协作臂——行属主不是当前用户时
 * 打「协作可见」Tag；本人属主行打「我的」。me 未装载（null）时不判协作。
 */
export function isCollabAttachment(
  att: Pick<AttachmentDto, 'ownerUserId'>,
  meUserId: string | null | undefined,
): boolean {
  return meUserId != null && att.ownerUserId !== meUserId;
}

export interface SourceSession {
  id: string;
  title: string | null;
}

/**
 * 来源会话解析（跳转/展示用）：绑定会话 `sessionId/sessionTitle` 优先；否则回落
 * 协作臂命中的可读会话 `contextSessionId/contextSessionTitle`（addendum §1.5
 * contextSession* 仅展示/跳转，不接过滤）。两者皆无 → null（未关联会话）。
 */
export function sourceSessionOf(
  att: Pick<
    AttachmentDto,
    'sessionId' | 'sessionTitle' | 'contextSessionId' | 'contextSessionTitle'
  >,
): SourceSession | null {
  if (att.sessionId) return { id: att.sessionId, title: att.sessionTitle ?? null };
  if (att.contextSessionId) {
    return { id: att.contextSessionId, title: att.contextSessionTitle ?? null };
  }
  return null;
}
