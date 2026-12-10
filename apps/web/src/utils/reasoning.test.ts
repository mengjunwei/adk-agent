import { describe, expect, it } from 'vitest';
import {
  estimateReasoningMs,
  lastReasoningLine,
  reasoningDurationText,
  reasoningSeconds,
} from '@/utils/reasoning';

describe('lastReasoningLine（参照 DOn 尾行提取）', () => {
  it('取最后一个非空行，key = 行号（空行 / 空白行跳过但占行号）', () => {
    expect(lastReasoningLine('第一行\n\n第二行\n  \n第三行')).toEqual({
      key: '4',
      text: '第三行',
    });
  });
  it('\\r\\n / \\r 换行规范化', () => {
    expect(lastReasoningLine('a\r\nb\rc')).toEqual({ key: '2', text: 'c' });
  });
  it('行文本两端空白裁剪；全空 / 空串返回 null', () => {
    expect(lastReasoningLine('  只有一行  ')).toEqual({ key: '0', text: '只有一行' });
    expect(lastReasoningLine('')).toBeNull();
    expect(lastReasoningLine('\n  \n\t\n')).toBeNull();
  });
});

describe('reasoningSeconds / reasoningDurationText（参照 Zkn 时长口径）', () => {
  it('秒数向上取整且至少 1 秒', () => {
    expect(reasoningSeconds(0)).toBe(1);
    expect(reasoningSeconds(1)).toBe(1);
    expect(reasoningSeconds(1000)).toBe(1);
    expect(reasoningSeconds(1001)).toBe(2);
    expect(reasoningSeconds(6400)).toBe(7);
  });
  it('时长未知（undefined / 非有限数）→「持续了几秒」', () => {
    expect(reasoningSeconds(undefined)).toBeUndefined();
    expect(reasoningSeconds(Number.NaN)).toBeUndefined();
    expect(reasoningDurationText(undefined)).toBe('持续了几秒');
  });
  it('已知时长 →「持续了 N 秒」', () => {
    expect(reasoningDurationText(5200)).toBe('持续了 6 秒');
    expect(reasoningDurationText(0)).toBe('持续了 1 秒');
  });
});

describe('estimateReasoningMs（回放思考时长估算）', () => {
  it('上一步结束 → 本行落库 的时间差', () => {
    expect(estimateReasoningMs('2026-12-09T02:25:30.439Z', '2026-12-09T02:25:39.924Z')).toBe(9485);
  });

  it('任一端缺失 / 解析失败 → undefined', () => {
    expect(estimateReasoningMs(null, '2026-12-09T02:25:39.924Z')).toBeUndefined();
    expect(estimateReasoningMs('2026-12-09T02:25:30.439Z', undefined)).toBeUndefined();
    expect(estimateReasoningMs('不是时间', '2026-12-09T02:25:39.924Z')).toBeUndefined();
  });

  it('非正 / 超上限（审批等待等长间隔）→ undefined', () => {
    expect(
      estimateReasoningMs('2026-12-09T02:25:39.924Z', '2026-12-09T02:25:39.924Z'),
    ).toBeUndefined();
    expect(
      estimateReasoningMs('2026-12-09T02:25:39.924Z', '2026-12-09T02:25:30.439Z'),
    ).toBeUndefined();
    expect(
      estimateReasoningMs('2026-12-09T02:25:39.924Z', '2026-12-09T03:00:00.000Z'),
    ).toBeUndefined();
    // 上限内（9 分 59 秒）照常估算
    expect(estimateReasoningMs('2026-12-09T02:50:01.000Z', '2026-12-09T03:00:00.000Z')).toBe(
      599000,
    );
  });
});
