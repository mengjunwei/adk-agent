// 附件展示辅助单测：大小格式化、图片形态双口径判定、Content-Disposition
// 下载名解析（item 272 G2 回放下载链的回退链口径）。
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  downloadAttachmentFile,
  downloadNameOf,
  filenameFromDisposition,
  formatSize,
  isImageAttachment,
} from '@/utils/attachments';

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

describe('filenameFromDisposition（item 272 G2 下载名回退链）', () => {
  it('filename*（RFC 5987 ext-value）优先：utf-8 percent 序列解码（中文名）', () => {
    expect(filenameFromDisposition(`attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf`)).toBe(
      '报告.pdf',
    );
    // charset 小写 / lang 段非空同收
    expect(filenameFromDisposition(`inline; filename*=utf-8'zh-CN'file%20name.zip`)).toBe(
      'file name.zip',
    );
  });

  it('filename* 优先于 filename 参：两者并存取 ext-value', () => {
    expect(
      filenameFromDisposition(
        `attachment; filename="fallback.pdf"; filename*=UTF-8''%E6%8A%A5.pdf`,
      ),
    ).toBe('报.pdf');
  });

  it('非 utf-8 字符集不盲解（防 mojibake）：回退 filename 参', () => {
    expect(
      filenameFromDisposition(
        `attachment; filename="fallback.pdf"; filename*=iso-8859-1''na%C3%AFve.pdf`,
      ),
    ).toBe('fallback.pdf');
    expect(filenameFromDisposition(`attachment; filename*=iso-8859-1''a.pdf`)).toBeNull();
  });

  it('非法 percent 序列：回退 filename 参', () => {
    expect(filenameFromDisposition(`attachment; filename="ok.pdf"; filename*=UTF-8''%zz.pdf`)).toBe(
      'ok.pdf',
    );
    expect(filenameFromDisposition(`attachment; filename*=UTF-8''%zz.pdf`)).toBeNull();
  });

  it('带引号 filename 参：转义还原', () => {
    expect(filenameFromDisposition(`attachment; filename="report.pdf"`)).toBe('report.pdf');
    expect(filenameFromDisposition(`attachment; filename="say \\"hi\\".pdf"`)).toBe('say "hi".pdf');
    expect(filenameFromDisposition(`attachment; filename="C:\\tmp\\a.pdf"`)).toBe('C:tmpa.pdf');
  });

  it('裸 token filename 参', () => {
    expect(filenameFromDisposition('attachment; filename=report.pdf')).toBe('report.pdf');
  });

  it('皆缺/空白/空串返回 null（调用方兜 file-{id}）', () => {
    expect(filenameFromDisposition(null)).toBeNull();
    expect(filenameFromDisposition(undefined)).toBeNull();
    expect(filenameFromDisposition('inline')).toBeNull();
    expect(filenameFromDisposition('attachment; filename="  "')).toBeNull();
    expect(filenameFromDisposition('attachment')).toBeNull();
  });
});

describe('downloadNameOf（item 272 G2 任务书回退链）', () => {
  it('Content-Disposition 有名：取解析名', () => {
    expect(downloadNameOf(`attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf`, 'f-1')).toBe(
      '报告.pdf',
    );
    expect(downloadNameOf('attachment; filename=report.pdf', 'f-1')).toBe('report.pdf');
  });

  it('头缺席/解析为空：回退 file-{id}', () => {
    expect(downloadNameOf(null, '01800000-0000-7000-8000-000000000009')).toBe(
      'file-01800000-0000-7000-8000-000000000009',
    );
    expect(downloadNameOf('inline', 'file-2')).toBe('file-file-2');
  });
});

// item 316 G7 F-3：下载实现自 MessageBubble 抽至 downloadAttachmentFile（库页/
// 抽屉/回放胶囊共用）——直出语义回归锁（Bearer fetch → Blob → a[download]）。
describe('downloadAttachmentFile（item 316 G7 F-3 抽取）', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('拉 /api/files/{id} → a[download] 下载名取 Content-Disposition filename*', async () => {
    const anchors: HTMLAnchorElement[] = [];
    vi.spyOn(HTMLElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      anchors.push(this);
    });
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      headers: new Headers({ 'content-disposition': `attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf` }),
      blob: () => Promise.resolve(new Blob(['pdf'], { type: 'application/pdf' })),
    });
    vi.stubGlobal('fetch', fetchMock);
    await downloadAttachmentFile('f-9');
    expect(fetchMock).toHaveBeenCalledWith('/api/files/f-9', { headers: undefined });
    expect(anchors).toHaveLength(1);
    expect(anchors[0]?.download).toBe('报告.pdf');
    expect(anchors[0]?.href).toMatch(/^blob:/);
  });

  it('响应头缺席回退 file-{id}；!ok 抛出（调用方落失败态）', async () => {
    const anchors: HTMLAnchorElement[] = [];
    vi.spyOn(HTMLElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      anchors.push(this);
    });
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({
        ok: true,
        headers: new Headers(),
        blob: () => Promise.resolve(new Blob(['x'])),
      }),
    );
    await downloadAttachmentFile('f-10');
    expect(anchors[0]?.download).toBe('file-f-10');

    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, headers: new Headers() }));
    await expect(downloadAttachmentFile('f-11')).rejects.toThrow();
  });
});
