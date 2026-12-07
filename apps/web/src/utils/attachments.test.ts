// 附件展示辅助单测：大小格式化与图片形态双口径判定。
import { describe, expect, it } from 'vitest';
import { formatSize, isImageAttachment } from '@/utils/attachments';

describe('formatSize', () => {
  it('小于 1KB 整数字节直出', () => {
    expect(formatSize(0)).toBe('0 B');
    expect(formatSize(512)).toBe('512 B');
    expect(formatSize(1023)).toBe('1023 B');
  });

  it('KB 区间一位小数', () => {
    expect(formatSize(1024)).toBe('1.0 KB');
    expect(formatSize(2048)).toBe('2.0 KB');
  });

  it('MB 区间一位小数', () => {
    expect(formatSize(1048576)).toBe('1.0 MB');
    expect(formatSize(5 * 1024 * 1024)).toBe('5.0 MB');
  });
});

describe('isImageAttachment', () => {
  it('wire kind=1 判图（mime 兜底缺失仍命中）', () => {
    expect(isImageAttachment({ kind: 1, mime: '' })).toBe(true);
  });

  it('mime image/* 判图（kind 缺省 0 时 mime 口径兜底）', () => {
    expect(isImageAttachment({ kind: 0, mime: 'image/jpeg' })).toBe(true);
    expect(isImageAttachment({ kind: 1, mime: 'IMAGE/PNG' })).toBe(true);
  });

  it('文档/文件形态不判图', () => {
    expect(isImageAttachment({ kind: 2, mime: 'application/pdf' })).toBe(false);
    expect(isImageAttachment({ kind: 3, mime: 'application/zip' })).toBe(false);
  });
});
