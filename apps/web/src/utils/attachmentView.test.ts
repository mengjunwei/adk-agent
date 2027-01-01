// 附件库展示层纯函数单测（item 316 G7 F-3）：origin/kind 文案（含未知值兜底）、
// 协作可见判定、来源会话解析（sessionId 优先 → contextSessionId 回落）。
import { describe, expect, it } from 'vitest';
import {
  isCollabAttachment,
  KIND_FILTER_OPTIONS,
  kindLabel,
  ORIGIN_FILTER_OPTIONS,
  originLabel,
  sourceSessionOf,
} from '@/utils/attachmentView';

describe('originLabel（0..4 与未知值兜底）', () => {
  it('五个来源档位文案', () => {
    expect(originLabel(0)).toBe('其他');
    expect(originLabel(1)).toBe('上传');
    expect(originLabel(2)).toBe('视觉产物');
    expect(originLabel(3)).toBe('工作区产物');
    expect(originLabel(4)).toBe('框架产物');
  });

  it('未知值 / null / undefined 兜底「其他」', () => {
    expect(originLabel(9)).toBe('其他');
    expect(originLabel(-1)).toBe('其他');
    expect(originLabel(null)).toBe('其他');
    expect(originLabel(undefined)).toBe('其他');
  });

  it('筛选选项覆盖 1..4 + 0（其他）', () => {
    expect(ORIGIN_FILTER_OPTIONS.map((o) => o.value)).toEqual([1, 2, 3, 4, 0]);
    expect(ORIGIN_FILTER_OPTIONS[0]?.label).toBe('我上传的');
  });
});

describe('kindLabel（1..3 与未知值兜底）', () => {
  it('三档类型文案', () => {
    expect(kindLabel(1)).toBe('图片');
    expect(kindLabel(2)).toBe('文档');
    expect(kindLabel(3)).toBe('文件');
  });

  it('未知值 / null / undefined 兜底「未知」', () => {
    expect(kindLabel(0)).toBe('未知');
    expect(kindLabel(9)).toBe('未知');
    expect(kindLabel(null)).toBe('未知');
    expect(kindLabel(undefined)).toBe('未知');
  });

  it('筛选选项为 1..3', () => {
    expect(KIND_FILTER_OPTIONS.map((o) => o.value)).toEqual([1, 2, 3]);
  });
});

describe('isCollabAttachment（ownerUserId !== me）', () => {
  it('属主非本人 → 协作可见', () => {
    expect(isCollabAttachment({ ownerUserId: 'u-2' }, 'u-1')).toBe(true);
  });

  it('属主本人 → 非协作（我的）', () => {
    expect(isCollabAttachment({ ownerUserId: 'u-1' }, 'u-1')).toBe(false);
  });

  it('me 未装载（null/undefined）→ 不判协作', () => {
    expect(isCollabAttachment({ ownerUserId: 'u-2' }, null)).toBe(false);
    expect(isCollabAttachment({ ownerUserId: 'u-2' }, undefined)).toBe(false);
  });
});

describe('sourceSessionOf（来源会话解析）', () => {
  it('sessionId 优先（绑定会话）', () => {
    expect(
      sourceSessionOf({
        sessionId: 's-bind',
        sessionTitle: '绑定会话',
        contextSessionId: 's-ctx',
        contextSessionTitle: '协作命中会话',
      }),
    ).toEqual({ id: 's-bind', title: '绑定会话' });
  });

  it('sessionId 为空回落 contextSessionId（协作臂）', () => {
    expect(
      sourceSessionOf({
        sessionId: null,
        sessionTitle: null,
        contextSessionId: 's-ctx',
        contextSessionTitle: '协作命中会话',
      }),
    ).toEqual({ id: 's-ctx', title: '协作命中会话' });
  });

  it('两者皆无 → null（未关联会话）', () => {
    expect(
      sourceSessionOf({
        sessionId: null,
        sessionTitle: null,
        contextSessionId: null,
        contextSessionTitle: null,
      }),
    ).toBeNull();
  });

  it('标题缺席保留 null（由展示层兜「未命名会话」）', () => {
    expect(
      sourceSessionOf({
        sessionId: 's-1',
        sessionTitle: null,
        contextSessionId: null,
        contextSessionTitle: null,
      }),
    ).toEqual({ id: 's-1', title: null });
  });
});
